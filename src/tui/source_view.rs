use super::async_open::{WorkerJob, WorkerPermit};
use crate::document::OrgCapabilities as _;
use crate::glyph_width::visible_width;
use crate::mode::ModeCapabilities as _;
use crate::mode::runtime::Runtime;
use crate::provenance;
use crate::resource::ResourceData;

use crate::retirement::Retired;
mod highlight;
pub(crate) use highlight::{highlight_excerpt, highlight_ordered_rows, visit_tree_rows};
mod index_cache;
mod interpretation;
use index_cache::IndexMap;
mod line_layout;
mod projection;
mod readiness;
pub(in crate::tui) mod reload;
mod search_work;
mod service;
mod visibility;
use service::SourceDemand;
mod typed_syntax;
use super::buffer;
use super::canvas::{self, Canvas, Patch, Style};
use super::fold_state::{FoldUndo, SharedFoldState, SourceFoldKey};
use super::frame_state::{SOURCE_DEMAND_DIRTY, SOURCE_RESULTS_DIRTY};
use super::header_line::{
    HeaderAccess, HeaderAnchor, HeaderLine, HeaderOutline, HeaderVisibility, WithHeader,
};
use super::keymap::Command as ViewCommand;
use super::line_wrap::LineWrapOwner;
use super::message_log::{Echo, EchoKind};
use super::motion::{
    MotionOptions, Move, Moved, OutlineLevels, OutlineMotion, PointMotion, RecenterCycle,
    WindowRows, half_page, scroll_key_move,
};
use super::narrowing::Narrowing;
use super::outline_tree::{
    Companion, OutlineFoldEntries, TreeEntries, TreeRows, TreeSearch as SourceTreeSearch,
    TreeViewport, TreeWindow, fold_children, fold_depth_plan,
};
pub(super) use super::search_ui::{QueryEdit, edit_query};
use super::search_ui::{
    SearchSelection, draw_line_result_occurrence, draw_result, line_indicator, match_patch,
    selection_counter, wheel_direction,
};
use super::window::{FrameLayout, MouseTarget};
use super::{
    CurrentLine, CurrentLineHighlight, CurrentLineOptions, FileLink, FileMark, LineContext,
    LinkHit, Orderless, SEARCH_PROMPT_STYLE, first_visible_match, search_line_in_bytes,
};
use crate::faces::{self, FaceId, SyntaxColours};
use crate::folds::Folds;
#[cfg(test)]
use crate::mode::mode_for;
use crate::source_outline;
use crossterm::event::KeyEvent;
use crossterm::event::{
    Event, KeyCode, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use interpretation::SourceInterpretation;
use pere_core::mode::MajorMode;
use pere_syntax::outline::Symbol;
use projection::{LiteralProjection, ProjectionColumns, ProjectionLines, ProjectionLinks};
#[cfg(test)]
use std::fs;
use std::{
    collections::{HashMap, HashSet},
    io,
    ops::Range,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use typed_syntax::{SyntaxChunk, SyntaxRow};

fn fold_key(symbol: &Symbol) -> SourceFoldKey {
    SourceFoldKey {
        byte: symbol.start_byte,
        depth: symbol.depth,
    }
}

fn fold_symbols(outline: &[Symbol], key: SourceFoldKey) -> impl Iterator<Item = (usize, &Symbol)> {
    let index = outline.partition_point(|symbol| symbol.start_byte < key.byte);
    outline[index..]
        .iter()
        .enumerate()
        .take_while(move |(_, symbol)| symbol.start_byte == key.byte)
        .filter(move |(_, symbol)| symbol.depth == key.depth)
        .map(move |(offset, symbol)| (index + offset, symbol))
}

fn fold_marker_lines(outline: &[Symbol], folds: &Folds<SourceFoldKey>) -> HashSet<usize> {
    folds
        .keys()
        .filter_map(|key| {
            fold_symbols(outline, *key)
                .next()
                .map(|(_, symbol)| symbol.line)
        })
        .collect()
}

const CHUNK: usize = 128;
/// Worker results one poll installs at most.
const MAX_RESULTS_PER_POLL: usize = 64;

#[derive(Clone, Copy, Debug)]
struct LineSpan {
    start: usize,
    end: usize,
    first: usize,
}

#[derive(Default)]
struct VisibleLines {
    spans: Vec<LineSpan>,
    len: usize,
    projected: Vec<(usize, usize)>,
    first_rows: Vec<Option<usize>>,
}

impl VisibleLines {
    fn rebuild(
        total: usize,
        outline: &[Symbol],
        folded: &Folds<SourceFoldKey>,
        zoom: Option<usize>,
    ) -> Self {
        let zoom = zoom
            .and_then(|index| outline.get(index))
            .map(|symbol| (symbol.line, symbol.end_line));
        Self::rebuild_within(total, outline, folded, zoom)
    }

    /// [`Self::rebuild`] narrowed to the lines `zoom` spans, inclusive.
    fn rebuild_within(
        total: usize,
        outline: &[Symbol],
        folded: &Folds<SourceFoldKey>,
        zoom: Option<(usize, usize)>,
    ) -> Self {
        let (start, end) = zoom.map_or((1, total), |(start, end)| (start, end.min(total)));
        if start > end {
            return Self::default();
        }
        let mut hidden: Vec<_> = folded
            .keys()
            .flat_map(|key| fold_symbols(outline, *key).map(|(_, symbol)| symbol))
            .filter(|symbol| symbol.line < symbol.end_line)
            .map(|symbol| (symbol.line + 1, symbol.end_line.min(total)))
            .filter(|(from, to)| *from <= *to && *to >= start && *from <= end)
            // A folded ancestor of the zoomed symbol would hide the whole
            // zoom; the zoom wins.
            .filter(|(from, to)| !(*from <= start && start <= *to))
            .collect();
        hidden.sort_unstable();
        let mut result = Self::default();
        let mut cursor = start;
        for (from, to) in hidden {
            if from > cursor {
                result.add(cursor, (from - 1).min(end));
            }
            cursor = cursor.max(to.saturating_add(1));
            if cursor > end {
                break;
            }
        }
        if cursor <= end {
            result.add(cursor, end);
        }
        result
    }

    fn add(&mut self, start: usize, end: usize) {
        if start <= end {
            self.spans.push(LineSpan {
                start,
                end,
                first: self.len,
            });
            self.len += end - start + 1;
        }
    }

    fn project_counts(&mut self, counts: &[usize]) {
        self.project_with(counts.len(), |line| counts[line - 1]);
    }

    fn project_with(&mut self, count: usize, rows: impl Fn(usize) -> usize) {
        self.projected.clear();
        self.first_rows.clear();
        self.first_rows.resize(count + 1, None);
        for span in &self.spans {
            #[cfg(test)]
            projection::record_metadata_lines(span.end - span.start + 1);
            for line in span.start..=span.end {
                self.first_rows[line] = Some(self.projected.len());
                self.projected
                    .extend((0..rows(line)).map(|part| (line, part)));
            }
        }
        self.len = self.projected.len();
    }

    fn part_at(&self, row: usize) -> usize {
        self.projected.get(row).map_or_default(|(_, part)| *part)
    }

    fn line_at(&self, row: usize) -> Option<usize> {
        if !self.first_rows.is_empty() {
            return self.projected.get(row).map(|(line, _)| *line);
        }
        let index = self
            .spans
            .partition_point(|span| span.first <= row)
            .checked_sub(1)?;
        let span = self.spans[index];
        (row < span.first + span.end - span.start + 1).then_some(span.start + row - span.first)
    }

    fn row_of(&self, line: usize) -> Option<usize> {
        if !self.first_rows.is_empty() {
            return self.first_rows.get(line).copied().flatten();
        }
        let index = self
            .spans
            .partition_point(|span| span.start <= line)
            .checked_sub(1)?;
        let span = self.spans[index];
        (line <= span.end).then_some(span.first + line - span.start)
    }

    fn nearest(&self, line: usize) -> Option<usize> {
        let index = self.spans.partition_point(|span| span.start <= line);
        if index == 0 {
            self.spans.first().map(|span| span.start)
        } else {
            let span = self.spans[index - 1];
            Some(line.min(span.end))
        }
    }
}

/// Folds and zoom saved when a preview starts, restored when it is cancelled.
#[derive(Clone, PartialEq, Eq)]
struct FoldLayout {
    top: SourceMark,
    undo: FoldUndo<SourceFoldKey>,
    zoom: Option<usize>,
}

#[derive(Clone, PartialEq, Eq)]
struct SymbolPicker {
    query: String,
    input_cursor: usize,
    matches: Vec<usize>,
    selected: usize,
    origin: SourceMark,
    layout: FoldLayout,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct SourceMark {
    pub(super) exact: Option<crate::position::LiteralPosition>,
    pub(super) line: usize,
    pub(super) column: usize,
    pub(super) screen_offset: usize,
}

#[derive(Clone, PartialEq, Eq)]
struct SourceSearch {
    session: super::search_ui::SearchSession,
    matches: Vec<usize>,
    origin: SourceMark,
    layout: FoldLayout,
    anchor_line: usize,
}

struct SourceSearchRows<'a> {
    view: &'a mut SourceView,
    proof_line: Option<usize>,
    permit: Option<&'a WorkerPermit>,
}

/// Candidate marker test for preparation and uncached search producers.
/// Retained interpretations answer from their precomputed per-line bits.
fn may_hold_link(line: &[u8]) -> bool {
    memchr::memmem::find(line, b"[[").is_some() || memchr::memmem::find(line, b"http").is_some()
}

struct SourceSearchProducer<'a> {
    text: std::borrow::Cow<'a, str>,
    literal: Option<&'a buffer::LiteralLine>,
    resource: &'a Arc<crate::resource::ResourceData>,
    source_start: usize,
    identity: bool,
}

fn plain_for_source<'a>(raw: &'a str, links: &CommentLinks) -> std::borrow::Cow<'a, str> {
    let plain_raw = raw.trim_end_matches(['\r', '\n']);
    if links.is_empty() && !plain_raw.contains('\t') && !plain_raw.chars().any(char::is_control) {
        return std::borrow::Cow::Borrowed(plain_raw);
    }
    let styled = if links.is_empty() {
        plain_raw.to_owned()
    } else {
        links.style(plain_raw)
    };
    std::borrow::Cow::Owned(buffer::LiteralLine::plain_text(&styled))
}

impl super::search_ui::SearchTextProducer for SourceSearchProducer<'_> {
    fn displayed_text(&self) -> &str {
        &self.text
    }

    fn proved_row_start(&self) -> Option<crate::position::SnapshotPosition> {
        self.proved_boundary(0, crate::document::Affinity::Before)
    }

    fn proved_boundary(
        &self,
        byte: usize,
        affinity: crate::document::Affinity,
    ) -> Option<crate::position::SnapshotPosition> {
        let source = if self.identity && self.text.is_char_boundary(byte) {
            byte
        } else {
            self.literal?.source_boundary(byte, affinity)?
        };
        let position = crate::position::LiteralPosition::new(
            self.resource,
            self.source_start.checked_add(source)?,
            affinity,
        )?;
        Some(crate::position::SnapshotPosition::Literal(position))
    }
}

impl super::search_ui::SearchRows for SourceSearchRows<'_> {
    type Producer<'a>
        = SourceSearchProducer<'a>
    where
        Self: 'a;

    fn row_range(&self) -> std::ops::Range<usize> {
        self.view.search_row_range()
    }

    fn check(&mut self) -> Result<(), String> {
        self.permit.map_or(Ok(()), WorkerPermit::check)
    }

    fn producer(&mut self, row: usize, prove_boundaries: bool) -> Option<Self::Producer<'_>> {
        if row == 0 || row > self.view.buffer.total {
            return None;
        }
        let source_start = *self.view.buffer.line_starts.get(row - 1)?;
        let has_literal = self.view.literal_lines.get(row - 1).is_some()
            || self
                .view
                .search_projection_cache
                .as_ref()
                .is_some_and(|(cached_row, _, _)| *cached_row == row);
        let (links, identity) = {
            let raw = self
                .view
                .source_line_bytes(row - 1)
                .trim_end_matches(['\r', '\n']);
            let cached_identity = self.view.search_identity_fact(row);
            let needs_text_projection = !cached_identity.unwrap_or(false) && !has_literal;
            let links = if cached_identity.is_none() || needs_text_projection {
                Some(if may_hold_link(raw.as_bytes()) {
                    self.view
                        .comment_links
                        .get(&row)
                        .cloned()
                        .unwrap_or_else(|| {
                            CommentLinks::parse_with_syntax(
                                raw,
                                0,
                                self.view.buffer.comment_link_syntax,
                            )
                        })
                } else {
                    CommentLinks::default()
                })
            } else {
                None
            };
            let identity = cached_identity.unwrap_or_else(|| {
                self.view
                    .search_identity_for_row(row, raw, links.as_ref().unwrap())
            });
            (links, identity)
        };
        self.view.prepare_literal_line(row);
        if prove_boundaries && self.view.literal_lines.get(row - 1).is_none() && !identity {
            self.view.ensure_search_projection(row);
        }
        let literal = self.view.literal_lines.get(row - 1).or_else(|| {
            self.view
                .search_projection_cache
                .as_ref()
                .filter(|(cached_row, _, _)| *cached_row == row)
                .map(|(_, _, projection)| projection)
        });
        let text = if identity {
            std::borrow::Cow::Borrowed(
                self.view
                    .source_line_bytes(row - 1)
                    .trim_end_matches(['\r', '\n']),
            )
        } else if let Some(literal) = literal {
            std::borrow::Cow::Borrowed(literal.plain.as_str())
        } else {
            plain_for_source(
                self.view
                    .source_line_bytes(row - 1)
                    .trim_end_matches(['\r', '\n']),
                links
                    .as_ref()
                    .expect("uncached source text needs link facts"),
            )
        };
        let identity = identity && literal.is_none();
        Some(SourceSearchProducer {
            text,
            literal,
            resource: &self.view.buffer.resource,
            source_start,
            identity,
        })
    }

    fn anchors_for_occurrence(
        &mut self,
        occurrence: super::search_ui::SearchOccurrence,
    ) -> Option<(
        crate::position::SnapshotPosition,
        crate::position::SnapshotPosition,
    )> {
        if self.proof_line.is_some_and(|line| line != occurrence.row) {
            return None;
        }
        super::search_ui::prove_occurrence(self, occurrence)
    }
}

impl std::ops::Deref for SourceSearch {
    type Target = super::search_ui::SearchSession;
    fn deref(&self) -> &Self::Target {
        &self.session
    }
}

impl std::ops::DerefMut for SourceSearch {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.session
    }
}

impl SourceSearch {
    fn rebase_if_wrapped(&mut self) {
        self.session.rebase_if_wrapped();
        if let Some(selected) = self.occurrences.selected() {
            self.anchor_line = selected.row;
        }
    }
}

impl SearchSelection for SymbolPicker {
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

impl SearchSelection for SourceSearch {
    fn match_count(&self) -> usize {
        self.occurrences.occurrences.len()
    }
    fn selected_index(&self) -> usize {
        self.occurrences.selected
    }
    fn select_index(&mut self, index: usize) {
        self.occurrences.selected = index;
    }
}

/// A link's line target, or the same "outside the file" failure an Org
/// file reports when the line is past its end. An empty file has line 1.
fn line_in_file(line: usize, total: usize) -> io::Result<usize> {
    if line > total.max(1) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("line {line} is outside the file"),
        ));
    }
    Ok(line)
}

/// Visible glyphs and their one-based source character columns. Hidden link
/// bytes still contribute source characters, while joined glyphs occupy one
/// display cluster. All position adapters consume this map.
fn source_glyphs<'a>(
    raw: &'a str,
    hidden: &'a [Range<usize>],
) -> impl Iterator<Item = (usize, &'a str)> {
    let raw = raw.trim_end_matches(['\r', '\n']);
    let mut at = 0;
    let mut count = 0;
    let mut hidden = hidden.iter().peekable();
    std::iter::from_fn(move || {
        loop {
            let ch = raw.get(at..)?.chars().next()?;
            while hidden.next_if(|range| range.end <= at).is_some() {}
            if hidden.peek().is_some_and(|range| range.contains(&at)) {
                at += ch.len_utf8();
                count += 1;
                continue;
            }
            let len = crate::render::glyph_len(&raw[at..]);
            let glyph = &raw[at..at + len];
            let column = count + 1;
            count += glyph.chars().count();
            at += len;
            return Some((column, glyph));
        }
    })
}

fn advance_glyph(column: usize, glyph: &str) -> usize {
    if glyph == "\t" {
        column + pere_text::tab_width(column)
    } else {
        column + visible_width(glyph)
    }
}

fn advance_text_column(mut column: usize, text: &str) -> usize {
    for (_, glyph) in source_glyphs(text, &[]) {
        column = advance_glyph(column, glyph);
    }
    column
}

/// Source character at an unwrapped display column. Clicking past the end
/// lands after the final source character, including hidden link syntax.
#[cfg(test)]
fn char_column_at(line: &str, hidden: &[Range<usize>], screen: usize) -> usize {
    let mut column = 0;
    for (source, glyph) in source_glyphs(line, hidden) {
        let next = advance_glyph(column, glyph);
        if screen < next {
            return source;
        }
        column = next;
    }
    line.trim_end_matches(['\r', '\n']).chars().count() + 1
}

/// The first bare URL of `raw` at or after byte `from`, as a byte range.
/// A scheme glued to a word (`xhttp://`) is not a URL.
fn next_bare_url(
    raw: &str,
    from: usize,
    visited: &mut impl FnMut(usize),
) -> Option<(usize, usize)> {
    let mut at = from;
    loop {
        let relative = raw[at..].find("http");
        visited(relative.map_or(raw.len() - at, |offset| offset + 4));
        let relative = relative?;
        let start = at + relative;
        let glued = raw[..start]
            .chars()
            .next_back()
            .is_some_and(char::is_alphanumeric);
        if !glued && let Some(len) = crate::render::bare_url_len(&raw[start..]) {
            return Some((start, start + len));
        }
        at = start + 4;
    }
}

/// One link in a source comment: the source bytes the row shows for it
/// (the label of a described Org link, else its target or the bare URL),
/// the display columns they take, and where it goes.
#[derive(Clone, Debug, PartialEq, Eq)]
struct CommentLink {
    shown: Range<usize>,
    source: Range<usize>,
    columns: Range<usize>,
    target: String,
}

/// The links inside the comment part of one source line, Org bracket links
/// (`[[…]]`) and bare `http(s)://` URLs, and the source bytes the row hides
/// for them: an Org link's brackets, and the target of one that has a
/// description, as Org documents draw them. This is the one map between the
/// line's source bytes and its display columns: the drawn text (`style`),
/// link hits (`hits`) and click columns (`char_column_at` over `hidden`)
/// all read it, and search and the landing pulse match the drawn text.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct CommentLinks {
    links: Vec<CommentLink>,
    /// Source byte ranges the row does not draw, sorted and disjoint.
    hidden: Vec<Range<usize>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CommentSearch {
    BracketOpener,
    BareUrl,
}

struct StyledSourceRow {
    text: String,
    links: CommentLinks,
}

impl CommentLinks {
    /// Parse a display line's comment links, draw them, and project the line.
    /// Every source literal producer that starts from undrawn display text uses
    /// this, so drawn links, hidden bytes and source proof agree. `syntax` is
    /// `None` for a line known to have no links.
    fn project_line(
        projector: &mut buffer::LiteralProjector,
        display: &str,
        raw: &str,
        syntax: Option<&dyn pere_core::mode::CommentLinks>,
        check: impl FnMut() -> Result<(), String>,
    ) -> Result<(buffer::LiteralLine, Self), String> {
        let links = Self::parse_with_syntax(display, 0, syntax);
        let styled = if links.is_empty() {
            std::borrow::Cow::Borrowed(display)
        } else {
            std::borrow::Cow::Owned(links.style(display))
        };
        let line = projector.project_source_checked(
            &styled,
            buffer::LiteralSource {
                raw,
                display,
                hidden: &links.hidden,
            },
            check,
        )?;
        Ok((line, links))
    }

    /// Parse `raw`, laying the display columns out from `origin` so tab
    /// stops match the row the line is drawn in.
    #[cfg(test)]
    fn parse(raw: &str, origin: usize) -> Self {
        Self::parse_with_syntax(raw, origin, Some(&pere_syntax::prog::CommonCommentLinks))
    }

    fn parse_with_syntax(
        raw: &str,
        origin: usize,
        syntax: Option<&dyn pere_core::mode::CommentLinks>,
    ) -> Self {
        Self::parse_with_work(raw, origin, syntax, |_, _| {})
    }

    fn parse_with_work(
        raw: &str,
        origin: usize,
        syntax: Option<&dyn pere_core::mode::CommentLinks>,
        mut visited: impl FnMut(CommentSearch, usize),
    ) -> Self {
        let raw = raw.trim_end_matches(['\r', '\n']);
        let mut found = Self::default();
        let Some(comment) = syntax.and_then(|syntax| syntax.comment_start(raw)) else {
            return found;
        };
        let mut cursor = comment;
        let mut column = origin;
        let mut column_at = 0;
        let mut brackets = true;
        // Outer None means unsearched; inner None retains a failed opener search.
        let mut bracket_candidate = None;
        // Outer None means unsearched; inner None retains a failed URL search.
        let mut bare = None;
        loop {
            if brackets
                && bracket_candidate.is_none_or(|candidate: Option<usize>| {
                    candidate.is_some_and(|open| open < cursor)
                })
            {
                visited(CommentSearch::BracketOpener, raw.len() - cursor);
                bracket_candidate = Some(raw[cursor..].find("[[").map(|at| cursor + at));
            }
            if bare.is_none_or(|candidate: Option<(usize, usize)>| {
                candidate.is_some_and(|(start, _)| start < cursor)
            }) {
                bare = Some(next_bare_url(raw, cursor, &mut |bytes| {
                    visited(CommentSearch::BareUrl, bytes)
                }));
            }
            let bracket = brackets.then(|| bracket_candidate.flatten()).flatten();
            let (start, end, shown, target) = match (bracket, bare.flatten()) {
                (Some(open), bare) if bare.is_none_or(|(url, _)| open < url) => {
                    let Some(close) = crate::render::org_link_close(&raw[open + 2..]) else {
                        brackets = false;
                        continue;
                    };
                    let end = open + 2 + close + 2;
                    let link = &raw[open + 2..end - 2];
                    let (target, shown) = match link.split_once("][") {
                        Some((target, label)) if !label.trim().is_empty() => {
                            let label_start = end - 2 - label.len();
                            (target, label_start..end - 2)
                        }
                        Some((target, _)) => (target, open + 2..open + 2 + target.len()),
                        None => (link, open + 2..end - 2),
                    };
                    (open, end, shown, target)
                }
                (_, Some((start, end))) => (start, end, start..end, &raw[start..end]),
                _ => break,
            };
            cursor = end;
            if target.trim().is_empty() {
                continue;
            }
            column = advance_text_column(column, &raw[column_at..start]);
            let first = column;
            column = advance_text_column(column, &raw[shown.clone()]);
            column_at = end;
            if start < shown.start {
                found.hidden.push(start..shown.start);
            }
            if shown.end < end {
                found.hidden.push(shown.end..end);
            }
            found.links.push(CommentLink {
                shown,
                source: start..end,
                columns: first..column,
                target: target.to_owned(),
            });
        }
        found
    }

    fn is_empty(&self) -> bool {
        self.links.is_empty()
    }

    /// The links as screen hits on `row`, `shift` columns further right.
    fn hits(&self, row: usize, shift: usize) -> impl Iterator<Item = LinkHit> + '_ {
        self.links.iter().map(move |link| LinkHit {
            anchor: false,
            row,
            start: link.columns.start + shift,
            end: link.columns.end + shift,
            target: link.target.clone(),
            prepared_offset: None,
        })
    }

    /// The drawn row for `text`, the line's ANSI-styled source (or the plain
    /// source) whose characters are the source line's: the hidden bytes are
    /// dropped and each shown link is painted in the link face, keeping
    /// every other cell and escape exactly as highlighted.
    fn style(&self, text: &str) -> String {
        let mut output = String::with_capacity(text.len() + self.links.len() * 48);
        self.write_visible(text, &mut output, true);
        output
    }

    /// Append `text` to `output` without the hidden bytes, keeping its
    /// escapes. With `link_face` each shown link is also painted in the link
    /// face inside the string; the canvas draw path leaves that to
    /// `paint_links`, over whatever colours the row has.
    fn write_visible(&self, text: &str, output: &mut String, link_face: bool) {
        if self.is_empty() {
            output.push_str(text);
            return;
        }
        let mut state = canvas::SgrState::default();
        let mut at = 0;
        let mut hidden = self.hidden.iter().peekable();
        let mut links = self.links.iter().peekable();
        let mut inside = false;
        let mut chars = text.char_indices().peekable();
        while let Some((index, ch)) = chars.next() {
            if ch == '\x1b' && chars.peek().is_some_and(|(_, next)| *next == '[') {
                let mut end = text.len();
                for (at, code) in chars.by_ref() {
                    if code == 'm' {
                        end = at + 1;
                        break;
                    }
                }
                let sequence = &text[index..end];
                state.update(sequence);
                if !inside {
                    output.push_str(sequence);
                }
                continue;
            }
            if inside && links.peek().is_some_and(|link| at >= link.shown.end) {
                output.push_str("\x1b[0m");
                output.push_str(state.prefix());
                inside = false;
                links.next();
            }
            while hidden.next_if(|range| range.end <= at).is_some() {}
            let visible = !hidden.peek().is_some_and(|range| range.contains(&at));
            if visible
                && link_face
                && !inside
                && links.peek().is_some_and(|link| link.shown.contains(&at))
            {
                output.push_str(faces::LINK.ansi); // links inside source comments
                inside = true;
            }
            if visible {
                output.push(ch);
            }
            at += ch.len_utf8();
        }
        if inside {
            output.push_str("\x1b[0m");
            output.push_str(state.prefix());
        }
    }

    /// The display column of source byte `at`: the bytes before it that the
    /// row does not draw are not counted. Source columns equal bytes only on
    /// the printable-ASCII rows that have typed syntax runs.
    fn shown_column(&self, at: usize) -> usize {
        let hidden: usize = self
            .hidden
            .iter()
            .take_while(|range| range.start < at)
            .map(|range| range.end.min(at) - range.start)
            .sum();
        at - hidden
    }

    /// Paint each shown link in the link face over the colours already on
    /// the row, whether they came from typed syntax or bat's ANSI text.
    fn paint_links<C: canvas::RowCanvas>(&self, canvas: &mut C, row: usize) {
        for link in &self.links {
            canvas.patch(
                row,
                link.columns.start,
                link.columns.end,
                Patch::face(&faces::LINK),
            );
        }
    }
}

#[derive(Clone)]
struct Request {
    epoch: usize,
    /// Chunks the view needs, most urgent first. A newer request replaces
    /// the worker's queue.
    chunks: Vec<usize>,
    /// Exact row offsets per chunk for a viewport-only request. None uses
    /// complete chunks; full_pass independently enables speculative warmup.
    visible: Option<Vec<Vec<usize>>>,
    full_pass: bool,
    /// The syntax colours to highlight them in. A change restyles requested
    /// rows and restarts an enabled full pass in the new colours.
    syntax: SyntaxColours,
    /// The interaction that asked, so requested chunks are traced as its
    /// stages; background pass chunks are not.
    context: Option<crate::event_trace::Context>,
    /// The requesting UI's transport, which may start after this producer.
    notification: crate::wake::NotificationContext,
}

/// A worker's answer, with the syntax colours it was highlighted in.
#[derive(Clone)]
enum HighlightResult {
    /// Rows depend only on the source and the syntax colours, never on the
    /// request that asked for them, so the view keeps every chunk it
    /// receives in its current colours.
    Chunk {
        epoch: usize,
        chunk: usize,
        visible: Option<Vec<usize>>,
        rows: Result<Arc<Vec<String>>, String>,
        typed: Option<Arc<SyntaxChunk>>,
        syntax: SyntaxColours,
        /// Rows parsed from a nearby line instead of from the top of the
        /// file. They stand in until exact rows for the chunk replace them.
        approximate: bool,
    },
    FullComplete(Result<(), String>, SyntaxColours, usize),
}

/// Warm the active syntax theme off the key path for a picker preview's
/// first source view.
pub(super) fn prefetch_syntax_theme() {
    highlight::prefetch_theme();
}

/// Whether a file gets the whole-file syntax pass: a file of at most 512
/// KiB with more than one chunk, in a mode that asks for the pass.
fn full_cache_eligible(mode: &'static MajorMode, bytes: usize, lines: usize) -> bool {
    mode.highlight().full_pass() && bytes <= 512 * 1024 && lines > CHUNK
}

/// Window demand separates precise previews, bounded prefetch, and speculative
/// whole-file cache warmup without changing visible-readiness requirements.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HighlightDemand {
    Visible,
    Nearby,
    FullCache,
}

/// Captured only by demand-producing mutations, never by an idle admission.
#[derive(Clone, Copy, PartialEq, Eq)]
struct DemandKey {
    top: usize,
    first: usize,
    height: usize,
    projection: u64,
    outline: u64,
    folds: u64,
    theme: u64,
    search: u64,
    selected: Option<usize>,
    matches: usize,
    picker_rows: usize,
    demand: HighlightDemand,
    tree: bool,
}

/// What the highlight worker needs to know about one file.
#[derive(Clone)]
struct WorkerSetup {
    #[cfg(test)]
    parsed_lines: Arc<std::sync::atomic::AtomicUsize>,
    source: Arc<crate::resource::ResourceBytes>,
    /// The source's line index, shared with the view; built by the worker
    /// when absent.
    line_starts: Option<Arc<Vec<usize>>>,
    path: PathBuf,
    total: usize,
    delta_rows: Option<Arc<Vec<String>>>,
    full_eligible: bool,
    demand: HighlightDemand,
    typed_eligible: bool,
    /// The mode supplies text facts; this worker owns their preparation and
    /// the single syntax parser/checkpoint lifetime.
    highlight: &'static dyn pere_syntax::highlight::Highlight,
    /// The syntax colours the view shows: the active theme's when the view
    /// was made or last restyled.
    syntax: SyntaxColours,
}

/// The most source bytes a partial projection lays out on the UI thread.
const PARTIAL_PROJECTION_BYTES: usize = 256 * 1024;

/// A queued chunk this far beyond the exact parse frontier first gets
/// approximate rows, so a deep first view does not wait for the parse of
/// every line above it.
const APPROXIMATE_DISTANCE: usize = 4 * highlight::APPROXIMATE_CONTEXT;

#[derive(Clone)]
struct HighlightWork {
    chunk: usize,
    visible: Option<Vec<usize>>,
}

/// Closing the worker's sender is also a readiness transition, including an
/// unwind. The receiver must not wait forever for a final row after failure.
struct SourcePublicationEnd(Option<Arc<AtomicU64>>);

impl Drop for SourcePublicationEnd {
    fn drop(&mut self) {
        if let Some(publications) = &self.0 {
            publications.fetch_add(1, Ordering::Release);
        }
        if self.0.is_some() {
            crate::wake::result_ready_for(crate::wake::SOURCE_RESULTS);
        }
    }
}

// Drop the sender-bearing publisher before the terminal readiness guard, even
// when the service closure never starts.
struct ActorPublication<P> {
    publish: P,
    _completion: SourcePublicationEnd,
}

fn spawn_highlight_actor(
    setup: WorkerSetup,
    requests: mpsc::Receiver<WorkerInput>,
    token: Arc<()>,
    publications: Option<Arc<AtomicU64>>,
    publish: impl FnMut(HighlightResult, bool) -> bool + Send + 'static,
) -> WorkerJob<()> {
    let context = crate::event_trace::current();
    let notification =
        crate::wake::NotificationContext::capture().for_worker(crate::wake::SOURCE_RESULTS);
    let publisher = ActorPublication {
        publish,
        _completion: SourcePublicationEnd(publications),
    };
    WorkerJob::spawn_service("Highlight source", move |_| {
        let _token = token;
        let mut notification = notification.install();
        let mut publisher = publisher;
        highlight_worker_publishing(
            setup,
            requests,
            context,
            &mut notification,
            &mut publisher.publish,
        );
        Ok(())
    })
}

/// Start the highlight worker thread. It holds `token` until it exits.
#[cfg(test)]
fn spawn_highlight_worker(
    setup: WorkerSetup,
    requests: mpsc::Receiver<WorkerInput>,
    results: crate::worker::UiSender<HighlightResult>,
    token: Arc<()>,
) -> WorkerJob<()> {
    spawn_highlight_actor(setup, requests, token, None, move |result, requested| {
        publish_highlight_result(&results, result, requested, &mut crate::wake::result_ready)
    })
}

fn spawn_highlight_worker_recording(
    setup: WorkerSetup,
    requests: mpsc::Receiver<WorkerInput>,
    results: crate::worker::UiSender<service::SourcePublication>,
    token: Arc<()>,
    publications: Arc<AtomicU64>,
    service: std::sync::Weak<service::SourceService>,
) -> WorkerJob<()> {
    let committed = publications.clone();
    spawn_highlight_actor(
        setup,
        requests,
        token,
        Some(publications),
        move |result, requested| {
            let Some(service) = service.upgrade() else {
                return false;
            };
            let Some(result) = service.prepare_publication(result) else {
                return true;
            };
            publish_highlight_result_recorded(
                &results,
                result,
                requested,
                &mut crate::wake::result_ready,
                Some(&committed),
            )
        },
    )
}

/// `context` is the interaction that opened the view; the worker's setup is
/// traced as its stages.
#[cfg(test)]
fn highlight_worker(
    setup: WorkerSetup,
    requests: mpsc::Receiver<WorkerInput>,
    results: crate::worker::UiSender<HighlightResult>,
    context: Option<crate::event_trace::Context>,
) {
    highlight_worker_notifying(setup, requests, results, context, crate::wake::result_ready);
}

/// Requested rows and terminal readiness transitions wake their consumer only
/// after publication. Background parsing keeps the existing quiet policy.
#[cfg(test)]
fn publish_highlight_result<T>(
    results: &crate::worker::UiSender<T>,
    result: T,
    requested: bool,
    notify: &mut impl FnMut(),
) -> bool {
    publish_highlight_result_recorded(results, result, requested, notify, None)
}

fn publish_highlight_result_recorded<T>(
    results: &crate::worker::UiSender<T>,
    result: T,
    requested: bool,
    notify: &mut impl FnMut(),
    publications: Option<&AtomicU64>,
) -> bool {
    crate::worker::publish_result(results, result, || {
        if let Some(publications) = publications {
            publications.fetch_add(1, Ordering::Release);
        }
        if requested {
            notify();
        }
    })
}

/// What the highlight worker reads.
enum WorkerInput {
    /// The service's aggregate demand; a newer one replaces older ones.
    Demand(Request),
    /// The colour runs of the whole source from its one parse, or None when
    /// that parse failed.
    Colours(Option<Arc<highlight::ColourRuns>>),
    #[cfg(test)]
    FixtureFence(mpsc::Sender<()>),
    #[cfg(test)]
    FixturePublication(Box<dyn FnOnce() + Send>),
}

/// The worker's input: the newest demand, and whole-source colours kept
/// for the worker to install when they arrive between demands.
struct Inbox<'a> {
    input: mpsc::Receiver<WorkerInput>,
    notification: &'a mut crate::wake::NotificationScope,
    colours: Option<Option<Arc<highlight::ColourRuns>>>,
    #[cfg(test)]
    fixture_fences: Vec<mpsc::Sender<()>>,
}

impl Inbox<'_> {
    /// The newest demand waiting, after waiting for any input when `block`;
    /// Err once the service has gone.
    fn next(&mut self, block: bool) -> Result<Option<Request>, ()> {
        let mut message = if block {
            Some(self.input.recv().map_err(drop)?)
        } else {
            match self.input.try_recv() {
                Ok(message) => Some(message),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(mpsc::TryRecvError::Disconnected) => return Err(()),
            }
        };
        let mut demand = None;
        while let Some(input) = message {
            match input {
                WorkerInput::Demand(request) => demand = Some(request),
                WorkerInput::Colours(runs) => self.colours = Some(runs),
                #[cfg(test)]
                WorkerInput::FixtureFence(fence) => self.fixture_fences.push(fence),
                #[cfg(test)]
                WorkerInput::FixturePublication(publish) => publish(),
            }
            message = self.input.try_recv().ok();
        }
        if let Some(request) = &demand {
            self.notification.update(request.notification.clone());
        }
        Ok(demand)
    }

    #[cfg(test)]
    fn fixture_idle(&mut self) {
        for fence in self.fixture_fences.drain(..) {
            let _ = fence.send(());
        }
    }
}

/// What colours one source on its worker: syntect's chunked parse, or a
/// tree-sitter mode's rows ([`highlight::TreeHighlighter`]). Both answer
/// the same queue of chunks; they differ in which chunk they can make next.
// One colourer lives on each worker thread's stack for its lifetime, so
// the variants' size difference costs nothing.
#[allow(clippy::large_enum_variant)]
enum Colourer<'a> {
    Syntect(highlight::ChunkHighlighter<'a>),
    Tree(highlight::TreeHighlighter<'a>),
}

/// The worker's next unit of work.
enum Next {
    /// `work` (removed from the queue when `from_queue` and not
    /// `approximate`), publishing its rows when `emit`.
    Work {
        work: HighlightWork,
        emit: bool,
        from_queue: bool,
        approximate: bool,
    },
    /// Nothing until new input arrives.
    Idle,
    /// Every queued chunk and the full pass are done.
    Done,
}

/// The rows already sent approximate in this epoch and theme, by chunk:
/// every row (None) or the listed offsets, ascending.
#[derive(Default)]
struct Approximated(HashMap<usize, Option<Vec<usize>>>);

impl Approximated {
    /// Whether `visible` rows of `chunk` (every row when None) were sent.
    fn covers(&self, chunk: usize, visible: Option<&[usize]>) -> bool {
        match (self.0.get(&chunk), visible) {
            (None, _) => false,
            (Some(None), _) => true,
            (Some(Some(_)), None) => false,
            (Some(Some(sent)), Some(wanted)) => wanted
                .iter()
                .all(|offset| sent.binary_search(offset).is_ok()),
        }
    }

    fn record(&mut self, chunk: usize, visible: Option<&[usize]>) {
        match (self.0.entry(chunk).or_insert(Some(Vec::new())), visible) {
            (sent @ Some(_), None) => *sent = None,
            (Some(sent), Some(rows)) => {
                sent.extend_from_slice(rows);
                sent.sort_unstable();
                sent.dedup();
            }
            (None, _) => {}
        }
    }

    fn clear(&mut self) {
        self.0.clear();
    }
}

/// Where the worker is in its queue and full pass, for choosing the next unit.
struct Progress<'q> {
    queue: &'q mut Vec<HighlightWork>,
    approximated: &'q mut Approximated,
    full_next: usize,
    pass_enabled: bool,
    chunk_count: usize,
}

impl Colourer<'_> {
    fn retheme(&mut self, syntax: SyntaxColours) {
        match self {
            // New colours over the same parse: every checkpoint stays.
            Self::Syntect(active) => active.retheme(highlight::theme(syntax.theme)),
            Self::Tree(active) => active.retheme(syntax),
        }
    }

    #[cfg(test)]
    fn parsed_lines(&self) -> usize {
        match self {
            Self::Syntect(active) => active.parsed_lines(),
            Self::Tree(_) => 0,
        }
    }

    /// The next unit. Syntect: a queued chunk that starts at a checkpoint,
    /// else approximate rows for a far queued chunk, which stays queued for
    /// its exact rows, else one chunk of progress toward the nearest queued
    /// chunk, else one chunk of the full pass. Tree-sitter: the most urgent
    /// queued chunk and then the full pass once its exact rows can be made;
    /// until then approximate rows for the rows each queued chunk asks for
    /// ([`highlight::TreeHighlighter::viewport_window`]; else the whole
    /// chunk), then nothing.
    fn next(&self, progress: Progress<'_>) -> Next {
        let Progress {
            queue,
            approximated,
            full_next,
            pass_enabled,
            chunk_count,
        } = progress;
        let full = || {
            if full_next < chunk_count {
                Next::Work {
                    work: HighlightWork {
                        chunk: full_next,
                        visible: None,
                    },
                    emit: true,
                    from_queue: false,
                    approximate: false,
                }
            } else {
                Next::Done
            }
        };
        match self {
            Self::Syntect(active) => {
                let reachable = active.reachable();
                let far = queue.iter().rposition(|work| {
                    (work.chunk + 1).saturating_sub(reachable) * CHUNK >= APPROXIMATE_DISTANCE
                        && !approximated.covers(work.chunk, None)
                });
                if let Some(position) = queue.iter().rposition(|work| work.chunk < reachable) {
                    Next::Work {
                        work: queue.remove(position),
                        emit: true,
                        from_queue: true,
                        approximate: false,
                    }
                } else if let Some(position) = far {
                    approximated.record(queue[position].chunk, None);
                    Next::Work {
                        work: queue[position].clone(),
                        emit: true,
                        from_queue: true,
                        approximate: true,
                    }
                } else if !queue.is_empty() {
                    Next::Work {
                        work: HighlightWork {
                            chunk: reachable - 1,
                            visible: None,
                        },
                        emit: pass_enabled && full_next == reachable - 1,
                        from_queue: false,
                        approximate: false,
                    }
                } else if full_next < chunk_count {
                    Next::Work {
                        work: HighlightWork {
                            chunk: full_next.min(reachable - 1),
                            visible: None,
                        },
                        emit: true,
                        from_queue: false,
                        approximate: false,
                    }
                } else {
                    Next::Done
                }
            }
            Self::Tree(active) if active.exact() => match queue.pop() {
                // Whole chunks: a run cache or window colours a chunk
                // about as cheaply as some of its rows.
                Some(work) => Next::Work {
                    work: HighlightWork {
                        chunk: work.chunk,
                        visible: None,
                    },
                    emit: true,
                    from_queue: true,
                    approximate: false,
                },
                None => full(),
            },
            Self::Tree(active) => {
                // The rows asked for, parsed only through the last, or the
                // whole chunk below the first.
                fn rows<'w>(
                    active: &highlight::TreeHighlighter<'_>,
                    work: &'w HighlightWork,
                ) -> Option<&'w [usize]> {
                    work.visible
                        .as_deref()
                        .filter(|_| active.viewport_window(work.chunk))
                }
                let viewport = |work| rows(active, work);
                match queue
                    .iter()
                    .rposition(|work| !approximated.covers(work.chunk, viewport(work)))
                {
                    Some(position) => {
                        let work = HighlightWork {
                            chunk: queue[position].chunk,
                            visible: viewport(&queue[position]).map(<[usize]>::to_vec),
                        };
                        approximated.record(work.chunk, work.visible.as_deref());
                        Next::Work {
                            work,
                            emit: true,
                            from_queue: true,
                            approximate: true,
                        }
                    }
                    None => Next::Idle,
                }
            }
        }
    }

    fn run(
        &mut self,
        work: &HighlightWork,
        emit: bool,
        approximate: bool,
        typed: bool,
    ) -> Result<Option<highlight::HighlightedChunk>, String> {
        match self {
            Self::Syntect(active) => match &work.visible {
                _ if approximate => active.highlight_approximate(work.chunk, typed).map(Some),
                Some(offsets) => active
                    .highlight_visible(work.chunk, offsets, typed)
                    .map(Some),
                None => active.highlight(work.chunk, emit, typed),
            },
            Self::Tree(active) => match &work.visible {
                Some(offsets) if approximate => {
                    active.visible_rows(work.chunk, offsets, typed).map(Some)
                }
                _ => active.rows(work.chunk, typed).map(Some),
            },
        }
    }
}

/// The tree-sitter colouring of a source the view parses whole, once, for
/// its outline and colours: a mode with a tree-sitter colour capability,
/// and a source of at most [`highlight::WHOLE_PARSE_BYTES`].
fn whole_parse(
    setup: &WorkerSetup,
) -> Option<&'static pere_syntax::ts_highlight::TreeSitterColour> {
    if setup.delta_rows.is_some() || setup.source.len() > highlight::WHOLE_PARSE_BYTES {
        return None;
    }
    setup.highlight.tree_sitter()
}

/// The syntax colours a source in `highlight`'s mode shows: the active
/// theme's, with its syntax faces only for a mode that colours by capture.
fn syntax_colours(highlight: &dyn pere_syntax::highlight::Highlight) -> SyntaxColours {
    let colours = faces::syntax_colours();
    if highlight.tree_sitter().is_some() {
        colours
    } else {
        colours.without_faces()
    }
}

/// The background highlight loop. Assets load once. Syntect state is kept
/// at every chunk boundary the parse has passed, so a chunk costs its own
/// lines plus any lines between the furthest parsed point and it; a
/// tree-sitter mode's exact rows come from its whole parse's runs. New
/// requests are read between chunks. With `full_eligible`, idle time walks
/// the rest of the file and reports completion.
#[cfg(test)]
fn highlight_worker_notifying(
    setup: WorkerSetup,
    requests: mpsc::Receiver<WorkerInput>,
    results: crate::worker::UiSender<HighlightResult>,
    context: Option<crate::event_trace::Context>,
    mut notify: impl FnMut(),
) {
    let mut notification = crate::wake::NotificationContext::capture()
        .for_worker(crate::wake::SOURCE_RESULTS)
        .install();
    highlight_worker_publishing(
        setup,
        requests,
        context,
        &mut notification,
        |result, requested| {
            publish_highlight_result_recorded(&results, result, requested, &mut notify, None)
        },
    );
}

fn highlight_worker_publishing(
    setup: WorkerSetup,
    requests: mpsc::Receiver<WorkerInput>,
    context: Option<crate::event_trace::Context>,
    notification: &mut crate::wake::NotificationScope,
    mut publish: impl FnMut(HighlightResult, bool) -> bool,
) {
    let whole = whole_parse(&setup).is_some();
    let WorkerSetup {
        #[cfg(test)]
        parsed_lines,
        source,
        line_starts,
        path,
        total,
        delta_rows,
        full_eligible,
        demand,
        typed_eligible,
        highlight,
        mut syntax,
    } = setup;
    let mut inbox = Inbox {
        input: requests,
        notification,
        colours: None,
        #[cfg(test)]
        fixture_fences: Vec::new(),
    };
    let mut epoch = 0;
    let chunk_count = total.div_ceil(CHUNK);
    if let Some(rows) = delta_rows {
        // Delta's rows carry delta's colours whatever the syntax theme.
        loop {
            #[cfg(test)]
            inbox.fixture_idle();
            let request = match inbox.next(true) {
                Ok(Some(request)) => request,
                Ok(None) => continue,
                Err(()) => return,
            };
            epoch = request.epoch;
            let mut visible = request.visible.map(Vec::into_iter);
            for chunk in request.chunks {
                let visible = visible.as_mut().and_then(Iterator::next);
                let rows = rows
                    .iter()
                    .skip(chunk * CHUNK)
                    .take(CHUNK)
                    .cloned()
                    .collect();
                let message = HighlightResult::Chunk {
                    epoch,
                    chunk,
                    visible,
                    rows: Ok(Arc::new(rows)),
                    typed: None,
                    syntax: request.syntax,
                    approximate: false,
                };
                if !publish(message, true) {
                    return;
                }
            }
        }
    }
    let setup_context = context.map(crate::event_trace::context_guard);
    let failed = || "Syntax highlighting failed; showing plain text".to_owned();
    let mut highlighter = if let Some(colour) = highlight.tree_sitter() {
        // A tree-sitter mode needs only its syntax theme, not bat's
        // grammars.
        let _stage = crate::event_trace::stage("syntax theme");
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            Colourer::Tree(highlight::TreeHighlighter::new(
                &source,
                line_starts.clone(),
                colour,
                syntax,
                whole,
            ))
        }))
        .map_err(|_| failed())
    } else {
        let assets_stage = crate::event_trace::stage("syntax assets");
        let assets = std::panic::catch_unwind(highlight::Assets::load).map_err(|_| failed());
        drop(assets_stage);
        let _stage = crate::event_trace::stage("syntax detection");
        assets.and_then(|assets| {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                assets.highlighter_with_fallback(
                    &source,
                    line_starts.clone(),
                    &path,
                    highlight.syntax(),
                    highlight.fallback_syntax(),
                    syntax.theme,
                )
            }))
            .unwrap_or_else(|_| Err(failed()))
            .map(Colourer::Syntect)
        })
    };
    drop(setup_context);
    let mut broken = highlighter.as_ref().err().cloned();
    let mut queue: Vec<HighlightWork> = Vec::new();
    // Next chunk the full pass emits; `chunk_count` once it has finished.
    let mut viewport_only = demand == HighlightDemand::Visible;
    let mut pass_enabled = full_eligible && demand == HighlightDemand::FullCache;
    let mut full_next = if pass_enabled { 0 } else { chunk_count };
    let mut full_reported = !pass_enabled;
    // Tree-sitter modes have no embedded regions to prepare.
    let mut regions_prepared = matches!(highlighter, Ok(Colourer::Tree(_)));
    // Chunks already sent approximate rows for this epoch and theme.
    let mut approximated = Approximated::default();
    // Detector polling coalesces into the same request stream. It does not
    // consume a request without leaving it for ordinary epoch/theme admission.
    let mut pending = None;
    // Nothing to do until new input arrives.
    let mut idle = false;
    // The interaction behind the newest request, whose chunks it traces.
    let mut request_context = None;
    loop {
        #[cfg(test)]
        if pending.is_none() && (idle || queue.is_empty() && full_reported) {
            inbox.fixture_idle();
        }
        let message = if pending.is_some() {
            pending.take()
        } else {
            match inbox.next(idle || queue.is_empty() && full_reported) {
                Ok(message) => message,
                Err(()) => return,
            }
        };
        if let Some(runs) = inbox.colours.take() {
            if let Ok(Colourer::Tree(active)) = &mut highlighter {
                active.install(runs);
            }
            idle = false;
        }
        if let Some(request) = message {
            idle = false;
            request_context = request.context;
            let epoch_changed = epoch != request.epoch;
            epoch = request.epoch;
            if epoch_changed || request.syntax != syntax {
                approximated.clear();
            }
            if request.syntax != syntax {
                syntax = request.syntax;
                if let Ok(active) = &mut highlighter {
                    active.retheme(syntax);
                }
                full_next = if pass_enabled { 0 } else { chunk_count };
                full_reported = !pass_enabled;
            }
            let changed_scope = epoch_changed
                || viewport_only != request.visible.is_some()
                || pass_enabled != request.full_pass;
            viewport_only = request.visible.is_some();
            pass_enabled = full_eligible && request.full_pass && !viewport_only;
            if changed_scope {
                full_next = if pass_enabled { 0 } else { chunk_count };
                full_reported = !pass_enabled;
            }
            let mut visible = request.visible.map(Vec::into_iter);
            queue = request
                .chunks
                .into_iter()
                .map(|chunk| HighlightWork {
                    chunk,
                    visible: visible.as_mut().and_then(Iterator::next),
                })
                .collect();
            queue.retain(|work| work.chunk < chunk_count);
            queue.reverse();
            continue;
        }
        let Ok(active) = &mut highlighter else {
            // No highlighter: answer every request with an error so the view
            // falls back to plain rows, and report the full pass as failed.
            let error = broken.clone().unwrap_or_default();
            for work in queue.drain(..).rev() {
                let message = HighlightResult::Chunk {
                    epoch,
                    chunk: work.chunk,
                    visible: work.visible,
                    rows: Err(error.clone()),
                    typed: None,
                    syntax,
                    approximate: false,
                };
                if !publish(message, true) {
                    return;
                }
            }
            if !full_reported {
                full_reported = true;
                if !publish(
                    HighlightResult::FullComplete(Err(error), syntax, epoch),
                    true,
                ) {
                    return;
                }
            }
            continue;
        };
        if !regions_prepared {
            let Colourer::Syntect(syntect) = active else {
                unreachable!("only syntect prepares embedded regions");
            };
            let mut disconnected = false;
            let mut cancelled = || {
                match inbox.next(false) {
                    Ok(Some(request)) => pending = Some(request),
                    Ok(None) => {}
                    Err(()) => disconnected = true,
                }
                disconnected
                    || pending
                        .as_ref()
                        .is_some_and(|request| request.chunks.is_empty() && !request.full_pass)
            };
            let plan = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                highlight.embedded_regions(&source, &mut cancelled)
            }));
            // Collect a request that arrived after the detector's final
            // poll before any old-demand chunk can be published.
            cancelled();
            if disconnected {
                return;
            }
            match plan {
                Ok(Some(regions)) => {
                    regions_prepared = true;
                    if let Err(error) = syntect.set_embedded_regions(regions) {
                        broken = Some(error);
                    }
                }
                Ok(None) => continue,
                Err(_) => {
                    regions_prepared = true;
                    broken =
                        Some("Embedded syntax detection failed; showing plain text".to_owned());
                }
            }
            // A request collected during detection goes through the usual
            // admission before any row can be published for the old demand.
            if pending.is_some() || broken.is_some() {
                continue;
            }
        }
        let queued = !queue.is_empty();
        let next = active.next(Progress {
            queue: &mut queue,
            approximated: &mut approximated,
            full_next,
            pass_enabled,
            chunk_count,
        });
        let (work, emit, from_queue, approximate) = match next {
            Next::Work {
                work,
                emit,
                from_queue,
                approximate,
            } => (work, emit, from_queue, approximate),
            Next::Idle => {
                idle = true;
                continue;
            }
            Next::Done => {
                if !full_reported {
                    full_reported = true;
                    let result = match &broken {
                        Some(error) => Err(error.clone()),
                        None => Ok(()),
                    };
                    if !publish(HighlightResult::FullComplete(result, syntax, epoch), true) {
                        return;
                    }
                }
                continue;
            }
        };
        let stage = if approximate {
            Some("approximate syntax chunk")
        } else if from_queue {
            Some("syntax chunk")
        } else if queued {
            Some("syntax context")
        } else {
            None
        };
        let chunk = work.chunk;
        // The span ends before publication, whose wake flushes it.
        let stage_context = stage
            .and(request_context)
            .map(crate::event_trace::context_guard);
        let stage_span = stage.and_then(crate::event_trace::stage);
        if stage_span.is_some() {
            crate::event_trace::attribute(
                "pere.syntax.chunk",
                crate::event_trace::AttributeValue::U64(work.chunk as u64),
            );
        }
        // Syntect approximates whole chunks; tree-sitter the rows asked for
        // where its window can start at the top.
        let tree = matches!(active, Colourer::Tree(_));
        let outcome = if let Some(error) = &broken {
            Err(error.clone())
        } else {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                active.run(&work, emit, approximate, typed_eligible)
            }))
            .unwrap_or_else(|_| Err("Syntax highlighting failed; showing plain text".to_owned()))
        };
        drop(stage_span);
        drop(stage_context);
        #[cfg(test)]
        parsed_lines.store(active.parsed_lines(), std::sync::atomic::Ordering::Relaxed);
        if approximate {
            // Exact rows follow from the queued work; a failed approximation
            // only means the view waits for them.
            if let Ok(Some(highlighted)) = outcome {
                // Every row made, the whole chunk unless only the visible
                // rows were asked for, so a later demand they cover is
                // answered until the chunk's exact rows arrive.
                let message = HighlightResult::Chunk {
                    epoch,
                    chunk,
                    visible: work.visible.filter(|_| tree),
                    rows: Ok(Arc::new(highlighted.rows)),
                    typed: highlighted.typed.map(Arc::new),
                    syntax,
                    approximate: true,
                };
                if !publish(message, true) {
                    return;
                }
            }
            continue;
        }
        if full_next == chunk && emit {
            full_next += 1;
        }
        let message = match outcome {
            Ok(Some(highlighted)) => HighlightResult::Chunk {
                epoch,
                chunk,
                visible: work.visible,
                rows: Ok(Arc::new(highlighted.rows)),
                typed: highlighted.typed.map(Arc::new),
                syntax,
                approximate: false,
            },
            Ok(None) => continue,
            Err(error) => {
                broken.get_or_insert(error.clone());
                if !from_queue {
                    // The parse failed at its furthest point, so no later
                    // chunk can ever be reached: fail everything that waits,
                    // end the full pass (reported as failed on the next
                    // turn), and never retry this chunk.
                    for waiting in queue.drain(..).rev() {
                        let message = HighlightResult::Chunk {
                            epoch,
                            chunk: waiting.chunk,
                            visible: waiting.visible,
                            rows: Err(error.clone()),
                            typed: None,
                            syntax,
                            approximate: false,
                        };
                        if !publish(message, true) {
                            return;
                        }
                    }
                    full_next = chunk_count;
                    if !emit {
                        continue;
                    }
                }
                HighlightResult::Chunk {
                    epoch,
                    chunk,
                    visible: work.visible,
                    rows: Err(error),
                    typed: None,
                    syntax,
                    approximate: false,
                }
            }
        };
        if !publish(message, from_queue) {
            return;
        }
    }
}

impl super::outline_tree::PreambleEntry for Symbol {
    fn start(&self) -> usize {
        self.line
    }
    fn level(&self) -> usize {
        self.depth
    }
    fn preamble(label: &'static str, start: usize, end: usize, level: usize) -> Self {
        Self {
            preamble: true,
            line: start,
            end_line: end - 1,
            depth: level,
            label: label.to_owned(),
            qualified: label.to_owned(),
            ..Default::default()
        }
    }
}

use crate::target_selection::select_symbol;

#[derive(Clone)]
struct PreparedOutline {
    symbols: Arc<Vec<Symbol>>,
    parents: Arc<Vec<usize>>,
    at_line: Arc<Vec<usize>>,
}

#[derive(Clone)]
struct SourceLabelKey(std::sync::Weak<Vec<Symbol>>);

impl PartialEq for SourceLabelKey {
    fn eq(&self, other: &Self) -> bool {
        std::sync::Weak::ptr_eq(&self.0, &other.0)
    }
}

struct SourceLabelSnapshot {
    key: SourceLabelKey,
    symbols: Arc<Vec<Symbol>>,
    #[cfg(test)]
    gate: Option<Arc<super::outline_tree::tests::LabelGate>>,
}

impl super::outline_tree::TreeLabelSnapshot for SourceLabelSnapshot {
    type Key = SourceLabelKey;
    type Labels = Retired<Vec<String>>;

    fn key(&self) -> Self::Key {
        self.key.clone()
    }

    fn prepare(self, permit: &crate::worker::WorkerPermit) -> Result<Self::Labels, String> {
        #[cfg(test)]
        if let Some(gate) = self.gate {
            gate.hold();
        }
        let mut labels = Vec::with_capacity(self.symbols.len());
        for symbol in self.symbols.iter() {
            permit.check()?;
            let mut text = String::new();
            if symbol.preamble {
                text.push_str(&symbol.label);
            } else {
                write_source_tree_row(&mut text, symbol, false, false);
            }
            labels.push(text);
        }
        permit.check()?;
        Ok(Retired::new(labels))
    }
}

fn prepare_outline(
    mut symbols: Vec<Symbol>,
    total: usize,
    mode: &'static pere_core::mode::MajorMode,
) -> PreparedOutline {
    super::outline_tree::include_preamble(&mut symbols, mode, 1);
    let mut parents = vec![usize::MAX; symbols.len()];
    let mut at_line = vec![usize::MAX; total.saturating_add(1)];
    let mut stack: Vec<usize> = Vec::new();
    let mut next = 0;
    for (line, at) in at_line.iter_mut().enumerate().take(total + 1).skip(1) {
        while let Some(symbol) = symbols.get(next).filter(|symbol| symbol.line <= line) {
            while stack.last().is_some_and(|index| {
                symbols[*index].depth >= symbol.depth || symbols[*index].end_line < line
            }) {
                stack.pop();
            }
            if let Some(parent) = stack.last() {
                parents[next] = *parent;
            }
            stack.push(next);
            next += 1;
        }
        while stack
            .last()
            .is_some_and(|index| symbols[*index].end_line < line)
        {
            stack.pop();
        }
        if let Some(index) = stack.last() {
            *at = *index;
        }
    }
    PreparedOutline {
        symbols: Arc::new(symbols),
        parents: Arc::new(parents),
        at_line: Arc::new(at_line),
    }
}

/// What a source window shows and where its keys go; the states exclude
/// each other.
// One inline search state per window keeps its hot fields contiguous and
// preserves allocation-free state transfers when exact marks retain snapshots.
#[allow(clippy::large_enum_variant)]
enum SourceMode {
    Source,
    /// Incremental search in the source.
    Search(SourceSearch),
}

impl SourceMode {
    /// The search, borrowing only the mode, so a draw loop can hold it while
    /// it writes other fields.
    fn search(&self) -> Option<&SourceSearch> {
        match self {
            Self::Search(search) => Some(search),
            _ => None,
        }
    }
}

struct SourceWindowStart {
    buffer: SourceInterpretation,
    point: usize,
    worker_setup: Box<WorkerSetup>,
    request_tx: SourceDemand,
    result_rx: crate::worker::UiReceiver<HighlightResult>,
    notice: Option<String>,
    #[cfg(test)]
    worker_token: Arc<()>,
}

pub(super) struct SourceView {
    pub(super) frame_id: super::window::FrameId,
    pub(super) window_id: super::window::WindowId,
    pub(super) buffer: SourceInterpretation,
    pub(in crate::tui) folded: Folds<SourceFoldKey>,
    fold_snapshot: Folds<SourceFoldKey>,
    fold_generation: u64,
    publish_folds: bool,
    pub(in crate::tui) resume_origin: Option<Retired<Box<reload::ResumeState>>>,
    fold_markers: HashSet<usize>,
    top: usize,
    point: usize,
    current_line_highlight: CurrentLineHighlight,
    /// The raw snapshot byte owns point; scalar columns are projection hints.
    point_position: Option<crate::position::LiteralPosition>,
    visual_point: Option<super::motion::VisualPoint>,
    cursor_visibility: super::cursor_visibility::CursorVisibility,
    point_column: Option<(usize, usize)>,
    width: usize,
    pub(super) height: usize,
    link_landing: Option<SourceMark>,
    link_flash: Option<super::LinkPulse>,
    /// Reused text of the linked row being drawn, so a warm frame allocates nothing for it.
    link_text: String,
    landing_target: Option<String>,
    /// The 1-based character column of the link's target on its line.
    landing_column: Option<usize>,
    /// Point's line and the top row after a jump placed before the outline
    /// arrived: the jump is placed again, by its symbol's rows, once it
    /// does, unless point or the top has moved since.
    jump_awaiting_outline: Option<(usize, usize)>,
    external_picker_rows: Option<usize>,
    picker_contents_only: bool,
    /// Contents interaction state; tree visibility is a layout fact.
    mode: SourceMode,
    tree_visible: bool,
    pointer_tree: Option<bool>,
    cache: IndexMap<Arc<Vec<String>>>,
    /// Ready row offsets of partially highlighted preview chunks. A missing
    /// entry means that every row of the cached chunk is ready.
    partial: IndexMap<[bool; CHUNK]>,
    typed_cache: IndexMap<Arc<SyntaxChunk>>,
    viewport_readiness: readiness::ViewportReadiness,
    /// Each attached window has independent demand and consumption progress.
    source_dirty: u32,
    demand_key: Option<DemandKey>,
    demand_scope_changed: bool,
    publication_seen: u64,
    #[cfg(test)]
    preparation_entries: usize,
    /// Cached chunks whose rows are approximate: drawable, but still
    /// requested until exact rows replace them.
    approximate: HashSet<usize>,
    pending: HashSet<usize>,
    /// Every chunk this view has requested, in order, for tests.
    #[cfg(test)]
    requested: Vec<usize>,
    /// Count actual demand scans, excluding already fulfilled whole-file demand.
    #[cfg(test)]
    request_scans: usize,
    /// Exact row coverage of outstanding viewport-only syntax requests.
    pending_visible: IndexMap<Vec<usize>>,
    request: SourceDemand,
    result: crate::worker::UiReceiver<HighlightResult>,
    /// Results a test's blocking wait took off the channel before `poll`
    /// handles them.
    #[cfg(test)]
    held_results: std::collections::VecDeque<HighlightResult>,
    /// The buffer's syntax configuration and current demand scope.
    worker_setup: Box<WorkerSetup>,
    /// The theme generation the view was last restyled for (see
    /// [`Self::restyle`]).
    theme_generation: u64,
    /// The worker is active rather than parked for a buried view.
    highlighting: bool,
    highlight_epoch: usize,
    /// Held by the running worker too, so tests can count live workers.
    #[cfg(test)]
    worker_token: Arc<()>,
    error: Option<String>,
    /// The last poll stopped at its result limit with results still queued.
    results_backlog: bool,
    /// Read by the scroll harness to pick its warm runs.
    #[cfg(test)]
    full_eligible: bool,
    full_pending: bool,
    fully_cached: bool,
    outline_started: bool,
    /// Terminal outline state, including a retained failure diagnostic.
    outline_ready: bool,
    outline_failure: Option<Arc<str>>,
    outline_generation: u64,
    zoom: Option<usize>,
    /// A startup zoom resolved before the outline arrived
    /// ([`Self::zoom_to_target`]): the symbol, which becomes `zoom` once
    /// the outline holds it.
    zoom_pending: Option<Symbol>,
    visible: VisibleLines,
    literal_lines: ProjectionLines,
    search_projection_cache: Option<(usize, usize, buffer::LiteralLine)>,
    projection_counts: Arc<Vec<usize>>,
    search_generation: u64,
    search_work: Option<Box<super::search_worker::SearchWork<search_work::Capture>>>,
    literal_styled: Vec<bool>,
    projection_width: usize,
    projection_wrapped: bool,
    projection_options: super::line_layout::WrapOptions,
    projection_generation: u64,
    /// Changes whenever rows' installed styling or projection changes, so a
    /// frame never keeps rows painted from older styling (C755).
    paint_revision: u64,
    horizontal_offset: usize,
    horizontal_hold: Option<super::cell_map::Hit>,
    horizontal_rows: Vec<Option<line_layout::HorizontalRow>>,
    literal_versions: Vec<u64>,
    literal_style_job: Option<WorkerJob<line_layout::StyledLine>>,
    literal_style_line: Option<usize>,
    point_part: Option<(usize, usize)>,
    literal_columns: ProjectionColumns,
    projection_job: Option<WorkerJob<Retired<projection::Reflow>>>,
    projection_recovery_window: Option<std::ops::Range<usize>>,
    projection_recovery_opening: Option<Option<usize>>,
    /// A failed request stays windowed until its geometry or policy changes.
    projection_failed: bool,
    projection_request_width: usize,
    projection_request_policy: Option<(bool, super::line_layout::WrapOptions)>,
    /// Lines of the adopted projection when it is a partial window, laid
    /// out around the viewport while the complete projection is prepared.
    projection_window: Option<std::ops::Range<usize>>,
    projection_opening: Option<(usize, bool)>,
    projection_header_end: Option<usize>,
    projection_header_pending: bool,
    picker: Option<SymbolPicker>,
    tree: Companion,
    /// The tree companion's width as the window's divider drag left it.
    tree_share: Option<super::window::TreeShare>,
    tree_lines: TreeRows,
    tree_labels: TreeRows,
    tree_label_identity: Option<SourceLabelKey>,
    tree_label_work: super::outline_tree::TreeLabelWork<SourceLabelSnapshot>,
    #[cfg(test)]
    tree_label_gate: Option<Arc<super::outline_tree::tests::LabelGate>>,
    tree_projection: super::outline_tree::TreeProjection,
    tree_levels: Vec<usize>,
    tree_projection_dirty: bool,
    recenter: RecenterCycle,
    /// The window's header line over this buffer's symbol outline.
    pub(super) header: HeaderLine,
    layout_cache: super::window::LayoutCache<super::window::LayoutKey>,
    /// The window's modeline, kept between frames.
    modeline: super::ModelineCache,
    comment_links: ProjectionLinks,
    visible_links: Vec<LinkHit>,
    hovered_link: Option<(usize, usize, usize)>,
    pending_link: Option<(String, bool)>,
    echo_message: Option<Echo>,
}

impl std::ops::Deref for SourceView {
    type Target = SourceInterpretation;
    fn deref(&self) -> &Self::Target {
        &self.buffer
    }
}
impl std::ops::DerefMut for SourceView {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.buffer
    }
}

impl HeaderAccess for SourceView {
    fn header(&self) -> &HeaderLine {
        &self.header
    }
    fn header_mut(&mut self) -> &mut HeaderLine {
        &mut self.header
    }
}

/// A source file's symbol outline for its header: the innermost symbol
/// enclosing contents point and its ancestors.
impl HeaderOutline for SourceView {
    fn header_inputs(&self, _anchor: HeaderAnchor) -> Option<super::header_line::HeaderInputs> {
        let mut inputs = self.layout_inputs(self.layout_request(super::ScreenSize {
            width: self.width,
            height: self.height,
        }));
        inputs.offset = *self.buffer.line_starts.get(self.point.checked_sub(1)?)?;
        Some(inputs)
    }

    fn header_node_range(&self, entry: usize, offset: usize) -> Option<(usize, usize)> {
        let node = self.buffer.outline.get(entry)?;
        let start_of = |line: usize| {
            self.buffer
                .line_starts
                .get(line.saturating_sub(1))
                .copied()
                .unwrap_or(self.buffer.source.len())
        };
        let mut start = start_of(node.line);
        let mut end = start_of(node.end_line.saturating_add(1));
        // Only a miss walks the descendants. Reuse checks this child-free
        // interval using offsets alone, including the parent's gaps after children.
        for child in self.buffer.outline.iter().skip(entry + 1) {
            if child.depth <= node.depth {
                break;
            }
            let child_start = start_of(child.line);
            let child_end = start_of(child.end_line.saturating_add(1));
            if child_end <= offset {
                start = start.max(child_end);
            } else if child_start > offset {
                end = end.min(child_start);
            } else {
                return None;
            }
        }
        (start <= offset && offset < end).then_some((start, end))
    }

    fn header_visibility(&self) -> HeaderVisibility {
        HeaderVisibility::Always
    }

    fn header_entry(&self, _anchor: HeaderAnchor) -> Option<usize> {
        self.symbol_index_at(self.point)
    }

    fn outline_parent(&self, entry: usize) -> Option<usize> {
        self.buffer
            .outline_parents
            .get(entry)
            .copied()
            .filter(|parent| *parent != usize::MAX)
    }

    fn entry_on_screen(&self, entry: usize) -> bool {
        self.visible
            .row_of(self.buffer.outline[entry].line)
            .is_some_and(|row| row >= self.top && row < self.top + self.viewport())
    }

    fn entry_is_preamble(&self, entry: usize) -> bool {
        self.buffer.outline[entry].preamble
    }

    fn initial_headerless_end(&self, body_width: usize) -> Option<usize> {
        if !self.outline_ready {
            return Some(usize::MAX);
        }
        if self.projection_header_end == Some(usize::MAX) {
            return self
                .layout_cache
                .header_boundary(self.projection_header_end, self.top);
        }
        let width_matches = !self.buffer.major_mode.row_projection().configurable_wrap()
            || !self.projection_wrapped
            || self.projection_width == body_width;
        let end = if self.projection_header_pending || !width_matches {
            None
        } else {
            self.projection_header_end
        };
        self.layout_cache.header_boundary(end, self.top)
    }

    fn entry_segment(&self, entry: usize, label: &mut String) -> (usize, usize) {
        let symbol = &self.buffer.outline[entry];
        label.push_str(&symbol.label);
        (symbol.line, symbol.depth + 1)
    }
}

impl SourceView {
    /// The opening source line for the current narrowing, if the outline has one.
    fn opening_line(&self) -> Option<usize> {
        self.zoom_extent().map(|(line, _)| line).or_else(|| {
            self.buffer
                .outline
                .first()
                .and_then(|entry| {
                    if entry.preamble {
                        self.buffer.outline.get(1)
                    } else {
                        Some(entry)
                    }
                })
                .map(|entry| entry.line)
        })
    }

    /// Record the opening boundary when the accepted rows or visibility change.
    fn prepare_header_end(&mut self) {
        self.projection_header_end = match self.opening_line() {
            None => Some(usize::MAX),
            Some(line)
                if self.projection_window.is_some()
                    && self.projection_opening != Some((line - 1, true)) =>
            {
                None
            }
            Some(line) => self.visible.row_of(line).and_then(|row| {
                let count = if self.projection_wrapped
                    && self.buffer.major_mode.row_projection().configurable_wrap()
                {
                    *self.projection_counts.get(line - 1)?
                } else {
                    1
                };
                row.checked_add(count)
            }),
        };
    }

    fn search(&self) -> Option<&SourceSearch> {
        self.mode.search()
    }

    fn search_mut(&mut self) -> Option<&mut SourceSearch> {
        match &mut self.mode {
            SourceMode::Search(search) => Some(search),
            _ => None,
        }
    }

    /// Starts a search in the source, or with `None` ends one.
    fn set_search(&mut self, search: Option<SourceSearch>) {
        if let Some(work) = self.search_work.as_mut() {
            work.cancel();
        }
        self.search_generation = self.search_generation.wrapping_add(1);
        match search {
            Some(search) => {
                debug_assert!(matches!(
                    self.mode,
                    SourceMode::Source | SourceMode::Search(_)
                ));
                self.search_projection_cache = None;
                self.mode = SourceMode::Search(search);
            }
            None => {
                if matches!(self.mode, SourceMode::Search(_)) {
                    self.mode = SourceMode::Source;
                }
                self.search_projection_cache = None;
            }
        }
    }

    fn take_search(&mut self) -> Option<SourceSearch> {
        if let Some(work) = self.search_work.as_mut() {
            work.cancel();
        }
        self.search_generation = self.search_generation.wrapping_add(1);
        self.search_projection_cache = None;
        match std::mem::replace(&mut self.mode, SourceMode::Source) {
            SourceMode::Search(search) => Some(search),
            other => {
                self.mode = other;
                None
            }
        }
    }

    /// The last top row: the end of the file sits a few rows above the
    /// bottom of the viewport (see `eof_max_top`).
    fn max_top(&self) -> usize {
        super::eof_max_top(0, self.visible.len, self.viewport())
    }

    fn tree_only(&self) -> bool {
        !(self.external_picker_rows.is_some() && self.picker_contents_only)
            && self.pointer_tree.unwrap_or(self.tree_visible)
    }
    fn set_tree_only(&mut self, tree: bool) {
        self.tree_visible = tree;
        if tree {
            self.tree.shown = true;
        }
        if !tree {
            self.set_tree_search(None);
        }
    }
    fn tree_search(&self) -> Option<&SourceTreeSearch> {
        self.tree.search.as_ref()
    }
    fn tree_search_mut(&mut self) -> Option<&mut SourceTreeSearch> {
        self.tree.search.as_mut()
    }
    fn set_tree_search(&mut self, search: Option<SourceTreeSearch>) {
        debug_assert!(self.tree_visible || search.is_none());
        if search.is_none() {
            self.tree_label_work.cancel();
        }
        self.tree.search = search;
    }
    fn take_tree_search(&mut self) -> Option<SourceTreeSearch> {
        self.tree_label_work.cancel();
        self.tree.search.take()
    }

    pub(super) fn mark_key(&self) -> (PathBuf, Option<String>) {
        (
            self.buffer.path.clone(),
            self.buffer.resource.revision.clone(),
        )
    }

    /// Park the buffer's worker while buried. Syntect's parser state is
    /// thread-affine, so the worker retains it while waiting for requests.
    /// Drop highlighted rows; dropping the buffer closes the channel and
    /// releases both the parked worker and its bounded checkpoints.
    /// Stop this window's demand without freeing its caches before a frame.
    pub(super) fn cancel_for_retirement(&mut self) {
        self.highlight_epoch = self.highlight_epoch.wrapping_add(1);
        self.request.cancel_for_retirement(self.highlight_epoch);
        if let Some(job) = &self.literal_style_job {
            job.cancel();
        }
        if let Some(job) = &self.projection_job {
            job.cancel();
        }
    }

    fn retire_uncached_styles(&mut self) {
        self.literal_lines.retain_chunks(
            &self.cache,
            &mut self.literal_styled,
            &mut self.literal_versions,
        );
    }

    pub(super) fn suspend_highlighting(&mut self) {
        self.paint_changed();
        self.literal_style_job = None;
        self.highlighting = false;
        if self.worker_setup.demand == HighlightDemand::FullCache {
            self.worker_setup.demand = HighlightDemand::Nearby;
        }
        self.highlight_epoch = self.highlight_epoch.wrapping_add(1);
        // An empty viewport request cancels queued chunks and the idle full
        // pass at the next chunk boundary, then the worker blocks on recv.
        self.request.suspend(self.highlight_epoch);
        self.cache = IndexMap::default();
        self.retire_uncached_styles();
        self.literal_styled.fill(false);
        self.partial.clear();
        self.typed_cache = IndexMap::default();
        self.approximate.clear();
        self.pending = HashSet::new();
        self.comment_links = ProjectionLinks::default();
        self.results_backlog = false;
        self.full_pending = false;
        self.fully_cached = false;
    }

    /// Wake the existing worker for a view shown again and request its rows.
    pub(super) fn resume_highlighting(&mut self) -> bool {
        if !self.highlighting {
            self.paint_changed();
            self.highlighting = true;
            self.pending.clear();
            self.pending_visible.clear();
            self.request_visible();
        }
        true
    }

    /// Whether this view has reconciled the current face generation.
    pub(super) fn styled_as_session(&self) -> bool {
        self.theme_generation == faces::generation()
    }

    /// Highlights the view again if the active theme's syntax colours
    /// changed since it was highlighted; returns whether they did. The
    /// highlighted rows go at once and the window holds its previous frame
    /// until the rows on screen arrive in the new colours (`StyledRows`,
    /// performance.org frame invariant 2); the worker keeps its parse, so
    /// only the chunks asked for are highlighted again. A theme change that
    /// leaves the syntax colours alone costs one comparison.
    pub(super) fn restyle(&mut self) -> bool {
        let generation = faces::generation();
        if self.theme_generation == generation {
            return false;
        }
        self.theme_generation = generation;
        self.paint_changed();
        self.literal_style_job = None;
        self.literal_styled.fill(false);
        let syntax = syntax_colours(self.worker_setup.highlight);
        if self.worker_setup.syntax == syntax {
            return false;
        }
        self.worker_setup.syntax = syntax;
        if self.worker_setup.delta_rows.is_some() {
            return false;
        }
        self.cache.clear();
        self.retire_uncached_styles();
        self.literal_styled.fill(false);
        self.partial.clear();
        self.typed_cache.clear();
        self.approximate.clear();
        self.pending.clear();
        self.pending_visible.clear();
        self.results_backlog = false;
        self.fully_cached = false;
        self.full_pending = self.highlighting
            && self.worker_setup.full_eligible
            && self.worker_setup.demand == HighlightDemand::FullCache;
        self.request_visible();
        true
    }

    /// A handle whose strong count is the number of holders alive: this
    /// view and its running highlight worker.
    #[cfg(test)]
    pub(super) fn highlight_worker_token(&self) -> std::sync::Weak<()> {
        Arc::downgrade(&self.worker_token)
    }

    /// A picker (`x f`, `x b`, `r`, `g m`) previews locations in this view.
    pub(super) fn previewing(&self) -> bool {
        self.external_picker_rows.is_some()
    }

    pub(super) fn accepts_global_mark_keys(&self) -> bool {
        self.search().is_none() && self.picker.is_none() && self.tree_search().is_none()
    }

    /// Whether this window has a symbol narrowing to widen.
    pub(super) fn narrowed(&self) -> bool {
        self.zoom.is_some() || self.zoom_pending.is_some()
    }

    /// The lines the zoom spans, inclusive: the zoomed symbol's, or the
    /// pending startup zoom's.
    fn zoom_extent(&self) -> Option<(usize, usize)> {
        self.zoom
            .and_then(|index| self.buffer.outline.get(index))
            .or(self.zoom_pending.as_ref())
            .map(|symbol| (symbol.line, symbol.end_line))
    }

    pub(super) fn input_mode(&self) -> Option<super::keymap::Mode> {
        use super::keymap::Mode;
        if self.picker.is_some() {
            Some(Mode::HeadingSearch)
        } else if self.tree_search().is_some() {
            Some(Mode::TreeSearch)
        } else if self.search().is_some() {
            Some(Mode::Isearch)
        } else if self.tree_only() {
            Some(Mode::Tree)
        } else {
            None
        }
    }

    pub(super) fn tree_unavailable_message(&self) -> Option<&str> {
        if !self.outline_ready {
            Some("Outline is still loading")
        } else {
            self.no_outline_message()
        }
    }

    /// Why no outline command can open: a terminal failure or no symbols.
    /// Imenu may still open while the parse runs, since its picker
    /// fills when the outline arrives.
    fn no_outline_message(&self) -> Option<&str> {
        self.outline_failure.as_deref().or_else(|| {
            (self.outline_ready && self.buffer.outline.is_empty()).then_some(buffer::NO_OUTLINE)
        })
    }

    pub(super) fn mark_snapshot(&self) -> Vec<SourceMark> {
        self.buffer.marks.snapshot()
    }

    pub(super) fn take_marks(&mut self) -> Vec<SourceMark> {
        self.buffer.marks.take()
    }

    /// Point, top line, folds and zoom, for tests that check a view comes
    /// back as it was left.
    #[cfg(test)]
    pub(super) fn view_state(&self) -> (usize, usize, Vec<usize>, Option<usize>) {
        let mut folded: Vec<_> = self
            .folded
            .keys()
            .flat_map(|key| fold_symbols(&self.buffer.outline, *key).map(|(index, _)| index))
            .collect();
        folded.sort_unstable();
        (self.point, self.top, folded, self.zoom)
    }

    /// Block, with no deadline, until the outline worker's result is
    /// installed. The wait ends when the worker sends or exits, so a loaded
    /// machine only makes it slower.
    #[cfg(test)]
    pub(in crate::tui) fn wait_for_outline(&mut self) {
        self.wait_until("source outline", |view| view.outline_ready);
    }

    /// Hold a valid syntax publication on the existing worker until dropped.
    #[cfg(test)]
    pub(super) fn gate_syntax_publication_for_test(&self) -> impl Drop + use<> {
        self.request
            .gate_fixture_publication(HighlightResult::Chunk {
                epoch: self.highlight_epoch,
                chunk: 0,
                visible: None,
                rows: Ok(Arc::clone(&self.cache[&0])),
                typed: self.typed_cache.get(&0).cloned(),
                syntax: self.worker_setup.syntax,
                approximate: false,
            })
    }

    #[cfg(test)]
    pub(super) fn settle_preview_styling_for_test(&mut self) {
        self.wait_until("preview visible syntax", Self::first_viewport_ready);
        self.request.wait_fixture_idle(|| {});
        self.poll();
        assert!(self.first_viewport_ready());
    }

    #[cfg(test)]
    pub(super) fn assert_preview_syntax_bounds_for_test(&self, height: usize, fresh: bool) {
        assert!(
            !self.outline_started,
            "preview must not force a whole parse"
        );
        assert_eq!(self.viewport(), height, "syntax and painted row budgets");
        let first = self.frame_layout().content_top(self.top);
        let lines: Vec<_> = (first..first + height)
            .filter_map(|row| self.visible.line_at(row))
            .collect();
        for &line in &lines {
            assert!(
                self.row_styled(line),
                "painted source line {line} has no syntax publication"
            );
        }
        if fresh {
            let last = *lines.last().unwrap();
            assert!(
                !self.row_styled(last + 1),
                "preview requested an offscreen source line"
            );
        }
    }

    /// Demand readiness can precede a queued syntax publication. Fence the
    /// worker after fitting, then install all publications preceding its idle
    /// receipt before accepting the parity fixture's first frame.
    #[cfg(test)]
    pub(super) fn wait_for_frame_fixture(&mut self) {
        self.wait_for_frame_fixture_observed(|| {});
    }

    #[cfg(test)]
    fn wait_for_frame_fixture_observed(&mut self, enqueued: impl FnOnce()) {
        self.wait_for_outline();
        let ready = |view: &Self| !view.waiting() && view.first_viewport_ready();
        self.wait_until("source frame syntax and projection", ready);
        self.request.wait_fixture_idle(enqueued);
        self.wait_until("source frame fenced publications", ready);
    }

    #[cfg(test)]
    pub(super) fn frame_fixture_state(&self) -> (u64, FrameLayout) {
        assert!(
            self.outline_ready && !self.waiting() && self.first_viewport_ready(),
            "source frame fixture: outline={} waiting={} viewport_ready={} projection_pending={} full_pending={} backlog={} paint={} projection={}",
            self.outline_ready,
            self.waiting(),
            self.first_viewport_ready(),
            self.projection_job.is_some(),
            self.full_pending,
            self.results_backlog,
            self.paint_revision,
            self.projection_generation
        );
        (self.paint_revision, self.frame_layout())
    }

    /// Block, with no deadline, until `done` holds, taking each worker
    /// result as it arrives: the outline first, then highlight results. The
    /// wait ends when a worker sends or exits, so a loaded machine only
    /// makes it slower; it fails when a worker has exited or nothing is
    /// pending.
    #[cfg(test)]
    pub(super) fn wait_until(&mut self, what: &str, done: impl Fn(&Self) -> bool) {
        loop {
            self.poll();
            if done(self) {
                return;
            }
            if !self.outline_ready && self.request.outline_started() {
                self.request.wait_outline();
                if let Some(outline) = self.request.outline() {
                    self.adopt_outline(outline);
                } else {
                    panic!("{what}: the outline worker ended");
                }
            } else if self.results_backlog {
                continue;
            } else if self.projection_job.is_some()
                || self.literal_style_job.is_some()
                || self.search_work_pending()
            {
                // Projection and syntax have independent result channels.
                // Waiting on the syntax service would miss a completed reflow.
                thread::sleep(Duration::from_millis(1));
            } else if self.waiting() {
                self.request.wait();
                match self.result.try_recv() {
                    Ok(result) => self.held_results.push_back(result),
                    Err(_) => {
                        self.poll();
                        if self.request.disconnected() {
                            assert!(done(self), "{what}: the highlight worker ended");
                            return;
                        }
                        // Central ingestion can consume an obsolete result or
                        // one needed only by a different subscriber. It does
                        // not imply this window's mailbox has a ready row.
                    }
                }
            } else {
                panic!("{what}: no worker result is pending");
            }
        }
    }

    pub(super) fn from_envelope(
        link: &FileLink,
        envelope: crate::loading::Envelope,
        width: usize,
        height: usize,
        catalog: &Arc<pere_core::mode::Catalog>,
    ) -> io::Result<Self> {
        Self::from_loaded_resource(
            link,
            envelope.mode,
            width,
            height,
            None,
            envelope.resource,
            envelope.styled.map(Arc::new),
            SourceRuntime::Create(catalog),
        )
    }

    /// Test construction under an empty session catalog.
    #[cfg(test)]
    pub(super) fn from_resource(
        link: &FileLink,
        major_mode: &'static MajorMode,
        width: usize,
        height: usize,
        picker: Option<buffer::PickerRows>,
        resource: Arc<crate::resource::ResourceData>,
    ) -> io::Result<Self> {
        Self::from_resource_in(
            link,
            major_mode,
            (width, height),
            picker,
            resource,
            &crate::test_fixtures::catalog(),
        )
    }

    /// `catalog` is the session catalog the new runtime keeps.
    pub(super) fn from_resource_in(
        link: &FileLink,
        major_mode: &'static MajorMode,
        (width, height): (usize, usize),
        picker: Option<buffer::PickerRows>,
        resource: Arc<crate::resource::ResourceData>,
        catalog: &Arc<pere_core::mode::Catalog>,
    ) -> io::Result<Self> {
        if resource.revision != link.revision {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "resource revision does not match source view",
            ));
        }
        Self::from_loaded_resource(
            link,
            major_mode,
            width,
            height,
            picker,
            resource,
            None,
            SourceRuntime::Create(catalog),
        )
    }

    /// Literal preparation has already been admitted by the caller; preserve
    /// the existing buffer's feature authority while building its projection.
    pub(super) fn from_prepared_resource(
        link: &FileLink,
        major_mode: &'static MajorMode,
        size: (usize, usize),
        resource: Arc<crate::resource::ResourceData>,
        runtime: crate::mode::runtime::Runtime,
        diagnostics: crate::mode::runtime::Diagnostics,
    ) -> io::Result<Self> {
        if resource.revision != link.revision {
            return Err(io::Error::other(
                "resource revision does not match source view",
            ));
        }
        Self::from_loaded_resource(
            link,
            major_mode,
            size.0,
            size.1,
            None,
            resource,
            None,
            SourceRuntime::Prepared(runtime, diagnostics),
        )
    }

    #[allow(clippy::too_many_arguments)] // Loaded resource, optional tool styling, and explicit feature authority.
    fn from_loaded_resource(
        link: &FileLink,
        major_mode: &'static MajorMode,
        width: usize,
        height: usize,
        picker: Option<buffer::PickerRows>,
        resource: Arc<crate::resource::ResourceData>,
        delta_rows: Option<Arc<Vec<String>>>,
        runtime: SourceRuntime<'_>,
    ) -> io::Result<Self> {
        let _stage = crate::event_trace::stage("source view construction");
        // A tree-sitter mode colours without bat's grammars.
        if delta_rows.is_none() && major_mode.highlight().tree_sitter().is_none() {
            highlight::Assets::prefetch();
        }
        let display_stage = crate::event_trace::stage("display text");
        let bytes = resource.display_bytes();
        drop(display_stage);
        let line_starts = Arc::clone(&resource.line_starts);
        let total = line_starts.len();
        let mut initial_outline = None;
        let mut notice = None;
        let point = if let Some(line) = link.line {
            line_in_file(line, total)?
        } else if let Some(search) = &link.search {
            if source_outline::is_structural_target(search) {
                // Languages without an outline, or a symbol the outline does
                // not have, fall back to the first line naming the symbol;
                // the file still opens, and the echo area says why.
                let resolved = if major_mode.symbols().is_some() {
                    source_outline::parse(major_mode, &bytes).and_then(|symbols| {
                        let resolved = source_outline::resolve_target(&symbols, search);
                        initial_outline = Some(symbols);
                        resolved.and_then(|line| {
                            line.ok_or_else(|| format!("source symbol {search:?} not found"))
                        })
                    })
                } else {
                    Err("no outline for this file type".to_owned())
                };
                match resolved {
                    Ok(line) => line,
                    Err(error) => {
                        let name = source_outline::structural_name(search);
                        match search_line_in_bytes(&bytes, name) {
                            Ok(line) => {
                                notice = Some(format!("{error}; showing the first match"));
                                line
                            }
                            Err(_) => {
                                notice = Some(error);
                                1
                            }
                        }
                    }
                }
            } else {
                search_line_in_bytes(&bytes, search)?
            }
        } else {
            1
        }
        .clamp(1, total.max(1));
        let path = link.path.clone();
        let path_label =
            super::modeline::resource_label(major_mode, &path, link.revision.as_deref(), &resource);
        let modified = resource.modified;
        let modified_label = modified.map(|modified| {
            super::format_modified_label(
                &super::local_time::at(modified),
                &super::local_time::now(),
            )
        });
        let (outline_tx, outline_rx) = crate::worker::ui_channel(crate::wake::SOURCE_RESULTS);
        let outline_start = if let Some(symbols) = initial_outline {
            let _ = outline_tx.publish(prepare_outline(symbols, total, major_mode));
            None
        } else {
            Some(outline_tx)
        };
        let full_eligible =
            delta_rows.is_none() && full_cache_eligible(major_mode, bytes.len(), total);
        let typed_eligible = delta_rows.is_none() && major_mode.highlight().typed_rows();
        let setup = WorkerSetup {
            #[cfg(test)]
            parsed_lines: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            source: Arc::clone(&bytes),
            line_starts: Some(Arc::clone(&line_starts)),
            path: path.clone(),
            total,
            delta_rows,
            full_eligible,
            demand: if picker.is_some() {
                HighlightDemand::Visible
            } else {
                HighlightDemand::FullCache
            },
            typed_eligible,
            highlight: major_mode.highlight(),
            syntax: syntax_colours(major_mode.highlight()),
        };
        let worker_setup = Box::new(setup.clone());
        let worker_token = Arc::new(());
        let (request_tx, result_rx) = service::SourceService::start(
            setup,
            Arc::clone(&worker_token),
            service::OutlineWork::new(outline_rx, outline_start),
        )?;
        let (runtime, diagnostics) = match runtime {
            SourceRuntime::Prepared(runtime, diagnostics) => (runtime, diagnostics),
            SourceRuntime::Create(catalog) => {
                let runtime = major_mode.create_runtime(&link.path, catalog);
                let diagnostics = runtime
                    .prepare_literal(&resource, crate::document::Escapes::Dropped)
                    .map_err(io::Error::other)?;
                (runtime, diagnostics)
            }
        };
        runtime.initialize(&resource);
        let comment_link_syntax = major_mode.comment_links();
        let link_candidates = if comment_link_syntax.is_some() {
            projection::link_candidates(&bytes, &line_starts)
        } else {
            Vec::new()
        };
        let buffer = SourceInterpretation {
            runtime,
            diagnostics,
            line_wrap: super::line_wrap::Settings::default(),
            service: request_tx.service(),
            projections: projection::ProjectionCache::new(),
            resource,
            major_mode,
            comment_link_syntax,
            path: link.path.clone(),
            path_label,
            modified_label,
            total,
            source: Arc::clone(&bytes),
            search_identity: Arc::new(
                (0..total)
                    .map(|_| std::sync::atomic::AtomicU8::new(0))
                    .collect(),
            ),
            link_candidates: Arc::new(link_candidates),
            line_starts,
            marks: super::mark_ring::MarkRing::default(),
            outline: Arc::new(Vec::new()),
            outline_parents: Arc::new(Vec::new()),
            outline_at_line: Arc::new(Vec::new()),
            visibility: SharedFoldState::new(Folds::new(), false),
        };
        let mut view = Self::new_window(
            SourceWindowStart {
                buffer,
                point,
                worker_setup,
                request_tx,
                result_rx,
                notice,
                #[cfg(test)]
                worker_token,
            },
            width,
            height,
            picker,
            link.search.clone(),
        );
        // Syntax demand waits until the view shows its target; until then
        // the viewport is still at the top of the file.
        view.highlighting = false;
        let layout_stage = crate::event_trace::stage("source layout");
        view.project_rows(view.frame_layout().rects.body.width);
        drop(layout_stage);
        if link.line.is_some() || link.search.is_some() {
            view.place_source_jump();
        }
        if let (Some(_), Some(column)) = (link.line, link.column) {
            view.landing_column = Some(column);
            view.set_source_column(view.point, column);
        }
        if picker.is_none() {
            view.start_outline();
        }
        view.current_line_highlight.set_picker(picker);
        view.highlighting = true;
        view.request_visible();
        Ok(view)
    }

    fn new_window(
        start: SourceWindowStart,
        width: usize,
        height: usize,
        picker: Option<buffer::PickerRows>,
        landing_target: Option<String>,
    ) -> Self {
        let SourceWindowStart {
            buffer,
            point,
            mut worker_setup,
            request_tx,
            result_rx,
            notice,
            #[cfg(test)]
            worker_token,
        } = start;
        // An attached ordinary window accepts its source independently of a
        // peer's preview scope. A retained nearby policy remains bounded.
        if picker.is_none() && worker_setup.demand == HighlightDemand::Visible {
            worker_setup.demand = HighlightDemand::FullCache;
        }
        let total = buffer.total;
        let full_eligible = worker_setup.full_eligible;
        let full_pending = full_eligible && worker_setup.demand == HighlightDemand::FullCache;
        Self {
            frame_id: super::window::FrameId(0),
            window_id: super::window::WindowId::FIRST,
            buffer,
            folded: Folds::new(),
            fold_snapshot: Folds::new(),
            fold_generation: u64::MAX,
            publish_folds: true,
            resume_origin: None,
            fold_markers: HashSet::new(),
            top: 0,
            point,
            current_line_highlight: CurrentLineHighlight::new(CurrentLineOptions::SOURCE),
            point_position: None,
            visual_point: None,
            cursor_visibility: Default::default(),
            point_column: None,
            width,
            height,
            link_landing: None,
            link_flash: None,
            link_text: String::new(),
            landing_target,
            landing_column: None,
            jump_awaiting_outline: None,
            external_picker_rows: picker.map(|picker| picker.rows),
            picker_contents_only: picker.is_none_or(|picker| picker.contents_only),
            mode: SourceMode::Source,
            tree_visible: false,
            pointer_tree: None,
            cache: IndexMap::default(),
            partial: IndexMap::default(),
            typed_cache: IndexMap::default(),
            viewport_readiness: readiness::ViewportReadiness::default(),
            source_dirty: SOURCE_DEMAND_DIRTY | SOURCE_RESULTS_DIRTY,
            demand_key: None,
            demand_scope_changed: false,
            publication_seen: 0,
            #[cfg(test)]
            preparation_entries: 0,
            approximate: HashSet::new(),
            pending: HashSet::new(),
            #[cfg(test)]
            requested: Vec::new(),
            #[cfg(test)]
            request_scans: 0,
            pending_visible: IndexMap::default(),
            request: request_tx,
            result: result_rx,
            #[cfg(test)]
            held_results: std::collections::VecDeque::new(),
            worker_setup,
            theme_generation: faces::generation(),
            highlighting: true,
            highlight_epoch: 0,
            #[cfg(test)]
            worker_token,
            error: None,
            results_backlog: false,
            #[cfg(test)]
            full_eligible,
            full_pending,
            fully_cached: false,
            outline_started: false,
            outline_ready: false,
            outline_failure: None,
            outline_generation: 0,
            zoom: None,
            zoom_pending: None,
            visible: VisibleLines::rebuild(total, &[], &Folds::new(), None),
            literal_lines: ProjectionLines::default(),
            search_projection_cache: None,
            projection_counts: Arc::new(Vec::new()),
            search_generation: 0,
            search_work: None,
            literal_styled: Vec::new(),
            projection_width: usize::MAX,
            projection_wrapped: true,
            projection_options: super::line_layout::WrapOptions::default(),
            projection_generation: 0,
            paint_revision: 0,
            horizontal_offset: 0,
            horizontal_hold: None,
            horizontal_rows: Vec::new(),
            literal_versions: Vec::new(),
            literal_style_job: None,
            literal_style_line: None,
            point_part: None,
            literal_columns: ProjectionColumns::default(),
            projection_job: None,
            projection_recovery_window: None,
            projection_recovery_opening: None,
            projection_failed: false,
            projection_request_width: usize::MAX,
            projection_request_policy: None,
            projection_window: None,
            projection_opening: None,
            projection_header_end: None,
            projection_header_pending: false,
            picker: None,
            tree: Companion::new(0),
            tree_share: None,
            tree_lines: TreeRows::default(),
            tree_labels: TreeRows::default(),
            tree_label_identity: None,
            tree_label_work: super::outline_tree::TreeLabelWork::default(),
            #[cfg(test)]
            tree_label_gate: None,
            tree_projection: super::outline_tree::TreeProjection::default(),
            tree_levels: Vec::new(),
            tree_projection_dirty: true,
            recenter: RecenterCycle::default(),
            header: HeaderLine::default(),
            layout_cache: Default::default(),
            modeline: super::ModelineCache::default(),
            comment_links: ProjectionLinks::default(),
            visible_links: Vec::new(),
            hovered_link: None,
            pending_link: None,
            echo_message: notice.map(Echo::from),
        }
    }

    pub(in crate::tui) fn capture_return_window(&mut self) -> super::navigation::WindowPreparation {
        let state = reload::State::capture(self);
        let create = self.capture_attached_view();
        Box::new(move |width, height, reference, mark, permit| {
            let mut view = create(width, height);
            view.prepare_worker_view();
            reload::ready_outline(&mut view, permit)?;
            let resource = view.resource.clone();
            let old = String::from_utf8_lossy(&state.resource.bytes);
            let new = String::from_utf8_lossy(&resource.bytes);
            let map = reload::Map::new(&state, &view, &old, &new, permit)?;
            state.restore_with_map(&mut view, &map, permit, false)?;
            view.restore_external_mark(mark.source_mark());
            view.frame_id = reference.frame;
            view.window_id = reference.window;
            if let Err(error) = view.wait_for_first_viewport(permit)
                && permit.cancelled()
            {
                return Err(error);
            }
            Ok(super::navigation::PreparedBuffer {
                view: super::navigation::Buffer::Source(Box::new(view)),
                publish: Some(Arc::new(|view| {
                    if let super::navigation::Buffer::Source(view) = view {
                        view.commit_worker_view();
                    }
                })),
            })
        })
    }

    pub(super) fn attached_view(&self, width: usize, height: usize) -> Self {
        self.capture_attached_view()(width, height)
    }

    pub(in crate::tui) fn capture_attached_view(
        &self,
    ) -> impl FnOnce(usize, usize) -> Self + Send + 'static + use<> {
        let (request_tx, result_rx) = self.buffer.service.attach();
        let start = SourceWindowStart {
            buffer: self.buffer.clone(),
            point: self.point,
            worker_setup: self.worker_setup.clone(),
            request_tx,
            result_rx,
            notice: None,
            #[cfg(test)]
            worker_token: self.worker_token.clone(),
        };
        let outline_ready = self.outline_ready;
        let outline_failure = self.outline_failure.clone();
        move |width, height| {
            let mut view = Self::new_window(start, width, height, None, None);
            view.outline_ready = outline_ready;
            view.outline_failure = outline_failure;
            view.rebuild_visibility(0);
            view.project_rows(view.frame_layout().rects.body.width);
            view.start_outline();
            view.request_visible();
            view
        }
    }

    pub(super) fn frame_layout(&self) -> super::window::FrameLayout {
        self.layout_for_size(super::ScreenSize {
            width: self.width,
            height: self.height,
        })
    }

    fn layout_for_size(&self, size: super::ScreenSize) -> super::window::FrameLayout {
        let request = self.layout_request(size);
        let mut inputs = self.layout_inputs(request);
        inputs.pending |= self.projection_header_pending;
        self.layout_cache.get(inputs.into(), || {
            let layout = super::window::ResponsivePolicy::resolve(request);
            layout
                .with_initial_header(
                    self.initial_headerless_end(layout.rects.body.width),
                    self.top,
                )
                .with_pending_header(!self.outline_ready)
                .with_preview_chrome(inputs.headerless)
        })
    }

    fn layout_request(&self, size: super::ScreenSize) -> super::window::LayoutRequest {
        let external_menu = self.external_picker_rows.is_some();
        let tree = self.tree_only();
        let mut request = super::window::LayoutRequest::for_screen(
            size,
            super::window::PanelSpace {
                active: external_menu
                    || if tree {
                        self.tree_search().is_some()
                    } else {
                        self.picker_rows_for_height(size.height) > 0 || self.search().is_some()
                    },
                capacity: self.external_picker_rows.map_or_else(
                    || {
                        if tree {
                            super::window::CandidateCapacity::Exact(0)
                        } else {
                            self.picker_capacity()
                        }
                    },
                    super::window::CandidateCapacity::Exact,
                ),
            },
            super::window::BodyMinimum(usize::from(tree)),
            !(external_menu && self.picker_contents_only) && self.tree.shown,
        )
        .focused(tree);
        request.window = self.window_id;
        request.frame = self.frame_id;
        request.tree_share = self.tree_share;
        request
    }

    fn layout_inputs(
        &self,
        request: super::window::LayoutRequest,
    ) -> super::header_line::HeaderInputs {
        super::header_line::HeaderInputs {
            offset: self.point,
            top: self.top,
            projection: self.projection_generation,
            outline: self.outline_generation,
            folds: self.fold_generation,
            narrowing: self.zoom_extent(),
            theme: crate::faces::generation(),
            geometry: request.into(),
            pending: !self.outline_ready,
            headerless: self.external_picker_rows.is_some() && self.picker_contents_only,
        }
    }

    pub(super) fn viewport(&self) -> usize {
        self.frame_layout().rects.body.height
    }

    fn start_outline(&mut self) {
        if self.outline_started {
            return;
        }
        self.outline_started = true;
        self.source_dirty |= SOURCE_RESULTS_DIRTY;
        crate::event_trace::record_work(
            crate::event_trace::WorkKind::Armed,
            u64::from(SOURCE_RESULTS_DIRTY),
        );
        self.request.start_outline(
            self.buffer.source.clone(),
            self.buffer.major_mode,
            self.buffer.total,
        );
    }

    pub(super) fn set_external_picker_rows(&mut self, rows: Option<usize>) {
        buffer::PickerPanel::set_picker(
            self,
            rows.map(|rows| buffer::PickerRows {
                rows,
                contents_only: false,
                current_line: false,
            }),
        );
    }

    #[cfg(test)]
    pub(super) fn is_fully_cached(&self) -> bool {
        self.fully_cached
    }

    pub(super) fn panel_geometry(&self) -> (usize, usize, usize, usize) {
        (
            self.width,
            self.height,
            1,
            if self.tree_only() {
                self.tree_rows()
            } else {
                self.viewport()
            },
        )
    }

    pub(super) fn mark(&self) -> SourceMark {
        self.current_mark()
    }

    pub(super) fn has_mark_at_point(&self) -> bool {
        self.buffer.marks.any(|mark| mark.line == self.point)
    }

    pub(in crate::tui) fn position_witness(
        &self,
        buffer: super::buffer_store::BufferId,
        layout: FrameLayout,
    ) -> super::cell_map::Witness {
        self.paint_witness(Some(buffer), layout)
            .proven()
            .expect("buffer supplied")
    }

    pub(in crate::tui) fn paint_witness(
        &self,
        buffer: Option<super::buffer_store::BufferId>,
        layout: super::window::FrameLayout,
    ) -> super::cell_map::PaintWitness {
        super::cell_map::PaintWitness {
            window: super::window::WindowRef {
                frame: layout.frame,
                window: layout.window,
            },
            buffer,
            snapshot: super::cell_map::Snapshot::Literal {
                display: self.buffer.source.clone(),
                raw: self.buffer.resource.clone(),
            },
            body: layout.rects.body,
            top: layout.content_top(self.top),
            layout: self.projection_generation,
            folds: self.fold_generation,
            scope: self.zoom,
        }
    }
    fn cell_position_valid(&self, line: usize, hit: super::cell_map::Hit) -> bool {
        self.buffer
            .resource
            .text()
            .is_ok_and(|text| hit.byte <= text.len() && text.is_char_boundary(hit.byte))
            && self
                .buffer
                .line_starts
                .partition_point(|start| *start <= hit.byte)
                .max(1)
                == line
    }
    pub(in crate::tui) fn accept_cell_position(&mut self, hit: super::cell_map::Hit) {
        if !self.cell_position_valid(self.point, hit) {
            return;
        }
        let line = self.point;
        let column = self.bounded_source_column(line, hit.byte, hit.affinity);
        self.cursor_visibility.explicit_motion();
        self.point_position =
            crate::position::LiteralPosition::new(&self.buffer.resource, hit.byte, hit.affinity);
        self.point_column = column.map(|column| (line, column));
    }

    fn set_source_column(&mut self, line: usize, column: usize) {
        self.cursor_visibility.explicit_motion();
        self.visual_point = None;
        self.point_column = Some((line, column));
        let byte = self
            .buffer
            .line_starts
            .get(line.saturating_sub(1))
            .copied()
            .and_then(|start| {
                let end = self
                    .buffer
                    .line_starts
                    .get(line)
                    .copied()
                    .unwrap_or(self.buffer.resource.bytes.len());
                let text = self.buffer.resource.text().ok()?.get(start..end)?;
                let text = text
                    .strip_suffix("\n")
                    .map_or(text, |text| text.trim_suffix("\r"));
                Some(
                    start
                        + text
                            .char_indices()
                            .nth(column.saturating_sub(1))
                            .map_or(text.len(), |(byte, _)| byte),
                )
            });
        self.point_position = byte.and_then(|byte| {
            crate::position::LiteralPosition::new(
                &self.buffer.resource,
                byte,
                crate::document::Affinity::Before,
            )
        });
    }
    fn source_point(&self) -> Option<crate::position::LiteralPosition> {
        self.point_position
            .as_ref()
            .filter(|position| {
                position.belongs_to(&self.buffer.resource)
                    && self
                        .buffer
                        .line_starts
                        .partition_point(|start| *start <= position.byte())
                        .max(1)
                        == self.point
            })
            .cloned()
            .or_else(|| {
                self.buffer
                    .line_starts
                    .get(self.point.saturating_sub(1))
                    .copied()
                    .and_then(|byte| {
                        crate::position::LiteralPosition::new(
                            &self.buffer.resource,
                            byte,
                            crate::document::Affinity::Before,
                        )
                    })
            })
    }
    pub(super) fn editor_column(&self) -> usize {
        self.point_column
            .filter(|(line, _)| *line == self.point)
            .map(|(_, column)| column)
            .or_else(|| {
                let point = self.source_point()?;
                let start = *self.buffer.line_starts.get(self.point.checked_sub(1)?)?;
                self.buffer
                    .resource
                    .text()
                    .ok()?
                    .get(start..point.byte())
                    .map(|prefix| prefix.chars().count() + 1)
            })
            .unwrap_or(1)
    }

    /// Cursor installation never walks a physical-line prefix. Prepared wrap
    /// bases and the previous exact column permit a bounded local calculation.
    /// When no such base applies, editor/mark consumers resolve the scalar
    /// column lazily from the retained exact byte.
    fn bounded_source_column(
        &self,
        line: usize,
        byte: usize,
        affinity: crate::document::Affinity,
    ) -> Option<usize> {
        const MAX_COLUMN_BYTES: usize = 4096;
        let text = self.buffer.resource.text().ok()?;
        let count_from = |base: usize, column: usize| {
            if base.abs_diff(byte) > MAX_COLUMN_BYTES {
                return None;
            }
            if byte >= base {
                Some(column + text.get(base..byte)?.chars().count())
            } else {
                column.checked_sub(text.get(byte..base)?.chars().count())
            }
        };
        if let Some((_, column)) = self
            .point_column
            .filter(|(old_line, _)| *old_line == line && self.point == line)
            && let Some(previous) = self.source_point()
            && let Some(column) = count_from(previous.byte(), column)
        {
            return Some(column);
        }
        let start = *self.buffer.line_starts.get(line.checked_sub(1)?)?;
        if Arc::ptr_eq(&self.buffer.source, &self.buffer.resource.bytes)
            && let Some((base, column)) = self.literal_lines.get(line - 1).and_then(|literal| {
                let part = literal.row_for_raw_byte(byte.checked_sub(start)?, affinity)?;
                let column = *self.literal_columns.get(line - 1)?.get(part)?;
                let run =
                    literal.rows.get(part)?.positions.iter().find(|run| {
                        run.kind != provenance::Kind::Hidden && !run.rendered.is_empty()
                    })?;
                Some((start + run.source.start, column))
            })
            && let Some(column) = count_from(base, column)
        {
            return Some(column);
        }
        count_from(start, 1)
    }

    /// Install a validated source identity without declaring user movement.
    /// Visibility reconciliation and deliberate cursor commands share this
    /// adapter; their caller owns the explicit-movement policy.
    fn install_source_anchor(&mut self, hit: super::cell_map::Hit) -> bool {
        let Some(position) =
            crate::position::LiteralPosition::new(&self.buffer.resource, hit.byte, hit.affinity)
        else {
            return false;
        };
        let line = self
            .buffer
            .line_starts
            .partition_point(|start| *start <= hit.byte)
            .max(1);
        if self.visible.row_of(line).is_none() {
            return false;
        }
        let Some(start) = self.buffer.line_starts.get(line - 1).copied() else {
            return false;
        };
        let column = self.bounded_source_column(line, hit.byte, hit.affinity);
        let part = self
            .literal_lines
            .get(line - 1)
            .and_then(|literal| literal.row_for_raw_byte(hit.byte - start, hit.affinity));
        self.visual_point = None;
        self.point = line;
        self.point_part = part.map(|part| (line, part));
        self.point_position = Some(position);
        self.point_column = column.map(|column| (line, column));
        self.keep_point_visible();
        true
    }

    pub(super) fn restore_external_mark(&mut self, mark: SourceMark) {
        self.restore_mark(mark);
    }

    fn scroll_content_from_mouse(&mut self, mouse: MouseEvent, body: Option<canvas::Rect>) {
        if body.is_some_and(|body| {
            (mouse.row as usize)
                .checked_sub(body.y)
                .is_some_and(|row| row < body.height)
                && (mouse.column as usize)
                    .checked_sub(body.x)
                    .is_some_and(|col| col < body.width)
        }) && let Some(direction) = wheel_direction(mouse.kind)
        {
            self.scroll(direction);
        }
    }

    fn handle_picker_mouse(&mut self, mouse: MouseEvent, layout: FrameLayout, target: MouseTarget) {
        let panel = layout.frame_panel();
        let changed = if target == MouseTarget::Frame(layout.frame) {
            if let Some(picker) = &mut self.picker {
                picker.mouse(
                    mouse.kind,
                    mouse.row as usize,
                    panel.candidates.y,
                    panel.candidates.height,
                )
            } else if let Some(search) = self.search_mut() {
                search.mouse(
                    mouse.kind,
                    mouse.row as usize,
                    panel.candidates.y,
                    panel.candidates.height,
                )
            } else {
                false
            }
        } else {
            false
        };
        if changed {
            if self.picker.is_some() {
                self.preview_picker();
            } else {
                self.search_mut().unwrap().rebase_if_wrapped();
                self.preview_search();
            }
        } else {
            self.scroll_content_from_mouse(mouse, layout.mouse_body(target));
        }
    }

    fn visible_row(&self) -> usize {
        if !self.projection_wrapped {
            return self.visible.row_of(self.point).unwrap_or(0);
        }
        let first = self.visible.row_of(self.point).unwrap_or(0);
        first
            + self
                .point_part
                .filter(|(line, _)| *line == self.point)
                .map_or_default(|(_, part)| part)
    }

    fn top_mark(&self) -> Option<SourceMark> {
        let line = self.visible.line_at(self.top)?;
        Some(SourceMark {
            exact: None,
            line,
            column: self
                .literal_columns
                .get(line.saturating_sub(1))
                .and_then(|columns| columns.get(self.visible.part_at(self.top)))
                .copied()
                .unwrap_or(1),
            screen_offset: 0,
        })
    }

    /// Resolve a logical source column through the already prepared wrap map.
    /// No text parsing or projection work belongs in layout adoption.
    fn row_for_source_mark(&self, mark: SourceMark) -> Option<usize> {
        let first = self.visible.row_of(mark.line)?;
        if !self.projection_wrapped {
            return Some(first);
        }
        if let Some(position) = mark
            .exact
            .as_ref()
            .filter(|position| position.belongs_to(&self.buffer.resource))
        {
            let start = *self.buffer.line_starts.get(mark.line.checked_sub(1)?)?;
            if let Some(part) = self.literal_lines.get(mark.line - 1).and_then(|literal| {
                literal.row_for_raw_byte(position.byte().checked_sub(start)?, position.affinity())
            }) {
                return Some(first + part);
            }
        }
        let part = self
            .literal_columns
            .get(mark.line.saturating_sub(1))
            .map_or_default(|columns| {
                columns
                    .partition_point(|column| *column <= mark.column)
                    .saturating_sub(1)
            });
        Some(first + part)
    }

    fn sync_point_part(&mut self) {
        if !self.projection_wrapped {
            self.point_part = None;
            return;
        }
        if let Some(position) = self.source_point() {
            let start = self
                .buffer
                .line_starts
                .get(self.point.saturating_sub(1))
                .copied();
            if let Some(part) = start
                .and_then(|start| position.byte().checked_sub(start))
                .and_then(|byte| {
                    self.literal_lines
                        .get(self.point - 1)
                        .and_then(|literal| literal.row_for_raw_byte(byte, position.affinity()))
                })
            {
                self.point_part = Some((self.point, part));
                return;
            }
        }
        if !self.literal_lines.is_empty() {
            self.comment_link_line(self.point);
        }
        self.point_part = self
            .literal_lines
            .get(self.point.saturating_sub(1))
            .map(|line| (self.point, line.row_at_column(self.display_point_column())));
    }

    fn display_point_column(&self) -> usize {
        if self.buffer.total == 0 {
            return 0;
        }
        let hidden = self
            .comment_links
            .get(&self.point)
            .map_or(&[][..], |links| &links.hidden);
        let mut column = 0;
        for (source, glyph) in source_glyphs(self.source_line_bytes(self.point - 1), hidden) {
            if source + glyph.chars().count() > self.editor_column() {
                break;
            }
            column = advance_glyph(column, glyph);
        }
        column
    }

    fn project_rows(&mut self, width: usize) {
        if !self.buffer.major_mode.row_projection().configurable_wrap() {
            return;
        }
        let wrapped = self.buffer.line_wrap.effective();
        let options = self.buffer.line_wrap.options();
        let width = if wrapped { width } else { 128 };
        let same_policy = self.projection_wrapped == wrapped && self.projection_options == options;
        self.projection_header_pending = self.projection_width != width || !same_policy;
        if self.projection_width == width && same_policy && self.projection_window.is_none() {
            self.projection_job = None;
            self.projection_recovery_window = None;
            self.projection_recovery_opening = None;
            self.projection_request_width = width;
            self.projection_request_policy = Some((wrapped, options));
            self.projection_failed = false;
            return;
        }
        let same_request = self.projection_request_width == width
            && self.projection_request_policy == Some((wrapped, options));
        if same_request && (self.projection_job.is_some() || self.projection_failed) {
            self.cover_viewport_projection();
            return;
        }
        let key = projection::Key {
            width,
            theme: faces::generation(),
            wrapped,
            options,
        };
        // A preview lays out only the lines around its viewport, and again
        // when its viewport leaves them. Its complete projection waits until
        // the view leaves the picker or its viewport exceeds the window budget.
        if self.previewing() && same_request && self.projection_window.is_some() {
            if !self.projection_covers_viewport() && !self.project_viewport_window() {
                self.prepare_complete_projection(key);
            }
            return;
        }
        self.projection_job = None;
        self.projection_recovery_window = None;
        self.projection_recovery_opening = None;
        self.projection_failed = false;
        self.projection_request_width = width;
        self.projection_request_policy = Some((wrapped, options));
        if let Some(ready) = self.buffer.projections.get(&key) {
            self.adopt_projection(ready);
            return;
        }
        if self.previewing() && self.project_viewport_window() {
            return;
        }
        self.prepare_complete_projection(key);
    }

    /// Project every line: on a worker for a large file, with the viewport's
    /// window laid out meanwhile, else here.
    fn prepare_complete_projection(&mut self, key: projection::Key) {
        let projection::Key {
            width,
            wrapped,
            options,
            ..
        } = key;
        if self.buffer.source.len() > 64 * 1024 {
            let source = Arc::clone(&self.buffer.source);
            let raw = self.buffer.resource.bytes.clone();
            let syntax = self.buffer.comment_link_syntax;
            let cache = self.buffer.projections.clone();
            self.projection_job = Some(WorkerJob::spawn_waking("Source reflow", move |permit| {
                cache
                    .prepare_projection(&source, &raw, key, syntax, permit)
                    .map(Into::into)
            }));
            self.cover_viewport_projection();
        } else {
            let prepared = Arc::new(
                LiteralProjection::prepare(
                    &self.buffer.source,
                    &self.buffer.resource.bytes,
                    width,
                    wrapped,
                    options,
                    self.buffer.comment_link_syntax,
                    None,
                )
                .expect("synchronous projection cannot be cancelled"),
            );
            self.buffer.projections.remember(key, prepared.clone());
            self.adopt_projection(prepared);
        }
    }

    /// The line indices the viewport shows.
    fn viewport_lines(&self) -> Option<std::ops::Range<usize>> {
        self.viewport_lines_at(self.frame_layout().content_top(self.top))
    }

    fn viewport_lines_at(&self, first: usize) -> Option<std::ops::Range<usize>> {
        let end = (first + self.viewport())
            .min(self.visible.len)
            .max(first + 1);
        let top = self.visible.line_at(first)?;
        let bottom = self.visible.line_at(end - 1).unwrap_or(top);
        Some(top - 1..bottom)
    }

    /// Whether the viewport needs no projection beyond the adopted one.
    fn projection_covers_viewport(&self) -> bool {
        if self.projection_request_policy.is_some_and(|policy| {
            self.projection_width != self.projection_request_width
                || policy != (self.projection_wrapped, self.projection_options)
        }) {
            return false;
        }
        match &self.projection_window {
            None => self.projection_job.is_none() && !self.projection_failed,
            Some(window) => self
                .viewport_lines()
                .is_none_or(|lines| window.start <= lines.start && lines.end <= window.end),
        }
    }

    /// While the complete projection is pending or has failed, lay out a
    /// window of lines around the viewport, so the first frame and early
    /// motion do not wait for every line of a large file. Lines outside the
    /// window count one row each until the complete projection replaces it.
    fn cover_viewport_projection(&mut self) {
        if self.projection_covers_viewport() {
            return;
        }
        self.project_viewport_window();
    }

    /// Adopt a projection of the requested width and policy for a window of
    /// lines around the viewport. False when the viewport has no lines or
    /// exceeds the window's byte budget; only the complete projection then
    /// covers it.
    fn project_viewport_window(&mut self) -> bool {
        let Some(lines) = self.viewport_lines() else {
            return false;
        };
        self.project_window(lines)
    }

    fn project_window(&mut self, lines: std::ops::Range<usize>) -> bool {
        let Some((wrapped, options)) = self.projection_request_policy else {
            return false;
        };
        // The window is laid out on the UI thread, so it is bounded in bytes:
        // very long lines or a wide fold wait for the worker instead.
        let starts = &self.buffer.line_starts;
        let byte = |line: usize| {
            starts
                .get(line)
                .copied()
                .unwrap_or(self.buffer.source.len())
        };
        let budget = PARTIAL_PROJECTION_BYTES / 4;
        if byte(lines.end) - byte(lines.start) > 2 * budget {
            return false;
        }
        // A preview re-windows when scrolled, so it lays out one viewport
        // around the visible lines rather than the open view's margin.
        let margin = if self.previewing() {
            self.viewport()
        } else {
            4 * self.viewport().max(16)
        };
        let low = byte(lines.start).saturating_sub(budget);
        let high = byte(lines.end) + budget;
        let window = lines
            .start
            .saturating_sub(margin)
            .max(starts.partition_point(|start| *start < low))
            ..(lines.end + margin).min(if high >= self.buffer.source.len() {
                starts.len()
            } else {
                starts
                    .partition_point(|start| *start <= high)
                    .saturating_sub(1)
            });
        if self.projection_failed {
            self.prepare_recovery_window(window, lines);
            return true;
        }
        let prepared = LiteralProjection::prepare_window(
            &self.buffer.source,
            &self.buffer.resource.bytes,
            self.projection_request_width,
            wrapped,
            options,
            self.buffer.comment_link_syntax,
            &self.buffer.line_starts,
            window,
            self.opening_line().map(|line| line - 1),
        );
        self.adopt_projection(Arc::new(prepared));
        true
    }

    /// Reuse the existing reflow job for a window-only recovery. Text remains
    /// byte-bounded; every whole-file count/map/vector is built on the worker.
    fn prepare_recovery_window(
        &mut self,
        window: std::ops::Range<usize>,
        viewport: std::ops::Range<usize>,
    ) {
        let opening = self.opening_line().map(|line| line - 1);
        if self.projection_job.is_some()
            && self.projection_recovery_opening == Some(opening)
            && self
                .projection_recovery_window
                .as_ref()
                .is_some_and(|pending| {
                    pending.start <= viewport.start && viewport.end <= pending.end
                })
        {
            return;
        }
        let source = self.buffer.source.clone();
        let raw = self.buffer.resource.bytes.clone();
        let starts = self.buffer.line_starts.clone();
        let outline = self.buffer.outline.clone();
        let visibility = self.buffer.visibility.clone();
        let total = self.buffer.total;
        let syntax = self.buffer.comment_link_syntax;
        let width = self.projection_request_width;
        let (wrapped, options) = self.projection_request_policy.expect("projection request");
        let zoom = self.zoom_extent();
        let outline_generation = self.outline_generation;
        let theme = faces::generation();
        // A borrowed view can have unpublished fold edits only while it is
        // itself on a worker. UI-owned views lend the shared fold owner instead
        // of copying a potentially whole-file fold set on UI.
        let local_folds =
            (!self.publish_folds).then(|| (self.fold_generation, self.folded.clone()));
        self.projection_recovery_window = Some(window.clone());
        self.projection_recovery_opening = Some(opening);
        self.projection_job = Some(WorkerJob::spawn_waking("Source reflow", move |permit| {
            permit.check()?;
            let (folds, folded) = match local_folds {
                Some(local) => local,
                None => visibility.fold_snapshot(permit)?,
            };
            let prepared = LiteralProjection::prepare_window(
                &source, &raw, width, wrapped, options, syntax, &starts, window, opening,
            );
            let mut visible = VisibleLines::rebuild_within(total, &outline, &folded, zoom);
            if wrapped {
                visible.project_counts(&prepared.counts);
            }
            let rows = projection::WindowRows {
                visible,
                styled: vec![false; total],
                versions: vec![0; total],
            };
            permit.check()?;
            Ok(Retired::new(projection::Reflow {
                projection: Arc::new(prepared),
                window: Some(projection::WindowAdoption {
                    rows: Retired::new(rows),
                    folds,
                    outline: outline_generation,
                    theme,
                    zoom,
                }),
                #[cfg(test)]
                drop_probe: None,
            }))
        }));
    }

    fn adopt_projection(&mut self, prepared: Arc<LiteralProjection>) {
        self.adopt_projection_rows(prepared, None);
    }

    fn adopt_projection_rows(
        &mut self,
        prepared: Arc<LiteralProjection>,
        metadata: Option<Retired<projection::WindowRows>>,
    ) {
        self.paint_changed();
        let layout = reload::capture_layout(self);
        let rows = self.viewport();
        // Rows above a partial projection's window are estimates, so the
        // kept top line can push point off screen when either side of the
        // swap is partial. Other reflows keep their existing anchoring.
        let estimated = self.projection_window.is_some() || !prepared.complete();
        let point_offset = self
            .visible_row()
            .checked_sub(self.frame_layout().content_top(self.top))
            .filter(|offset| estimated && *offset < rows);
        self.projection_window = (!prepared.complete()).then(|| prepared.window());
        self.projection_opening = prepared.opening;
        if prepared.complete() {
            self.projection_failed = false;
        }
        self.projection_width = prepared.width;
        self.projection_wrapped = prepared.wrapped;
        self.projection_options = prepared.options;
        self.projection_header_pending = false;
        self.projection_generation = self.projection_generation.wrapping_add(1);
        self.horizontal_rows.clear();
        self.literal_style_job = None;
        if self.projection_wrapped {
            self.horizontal_offset = 0;
        }
        self.search_projection_cache = None;
        let old_counts = std::mem::replace(&mut self.projection_counts, prepared.counts.clone());
        self.literal_lines = ProjectionLines::new(prepared.lines.clone(), prepared.first);
        self.literal_columns = ProjectionColumns::new(prepared.columns.clone(), prepared.first);
        self.comment_links = ProjectionLinks::new(prepared.links.clone());
        if let Some(rows) = metadata {
            let rows = rows.into_inner();
            let previous = projection::WindowRows {
                visible: std::mem::replace(&mut self.visible, rows.visible),
                styled: std::mem::replace(&mut self.literal_styled, rows.styled),
                versions: std::mem::replace(&mut self.literal_versions, rows.versions),
            };
            drop(Retired::new((previous, old_counts)));
        } else {
            drop(old_counts);
            #[cfg(test)]
            projection::record_metadata_lines(self.buffer.total);
            self.literal_styled.clear();
            self.literal_styled.resize(self.buffer.total, false);
            self.literal_versions.clear();
            self.literal_versions.resize(self.buffer.total, 0);
            self.visible = VisibleLines::rebuild_within(
                self.buffer.total,
                self.buffer.outline.as_ref(),
                &self.folded,
                self.zoom_extent(),
            );
            if self.projection_wrapped {
                self.visible.project_counts(&self.projection_counts);
            }
        }
        self.prepare_header_end();
        self.sync_point_part();
        let (_, top) = layout.rows(|mark| self.row_for_source_mark(mark), self.visible_row());
        self.top = top.min(self.max_top());
        if let Some(offset) = point_offset {
            // Keep a visible point at its screen row.
            let covered = self.frame_layout().content_top(0);
            let first = self.top + covered;
            let row = self.visible_row();
            if row < first || row >= first + rows {
                self.top = row
                    .saturating_sub(offset)
                    .saturating_sub(covered)
                    .min(self.max_top());
            }
        }
        self.current_line_highlight = layout.highlight.carried_to(self.point_line());
        self.request_visible();
    }

    fn prepare_literal_line(&mut self, line: usize) {
        let index = line - 1;
        if self.literal_lines.get(index).is_none() || self.literal_styled[index] {
            return;
        }
        let chunk = index / CHUNK;
        let offset = index % CHUNK;
        // Typed rows already paint their complete ASCII styles over the
        // accepted literal geometry. Reconstructing that geometry from ANSI
        // duplicates work and producer-proof allocations on the draw path.
        // Do not mark ANSI geometry styled: the typed cache may later retire,
        // in which case the ordinary fallback must still be prepared.
        if self
            .typed_cache
            .get(&chunk)
            .is_some_and(|rows| rows.row(offset).is_some())
        {
            return;
        }
        let Some(styled) = self
            .cache
            .get(&chunk)
            .and_then(|rows| rows.get(offset))
            .filter(|_| self.partial.get(&chunk).is_none_or(|ready| ready[offset]))
        else {
            return;
        };
        if styled.len() > 64 * 1024 {
            self.prepare_large_literal_style(line);
            return;
        }
        let text = self
            .comment_links
            .get(&line)
            .map_or_else(|| styled.clone(), |links| links.style(styled));
        let start = self.buffer.line_starts[index];
        let end = self
            .buffer
            .line_starts
            .get(index + 1)
            .copied()
            .unwrap_or(self.buffer.source.len());
        let raw = self
            .buffer
            .resource
            .text()
            .ok()
            .and_then(|text| text.get(start..end));
        let display = self
            .buffer
            .source
            .text()
            .ok()
            .and_then(|text| text.get(start..end));
        let prepared = match (raw, display) {
            (Some(raw), Some(display)) => {
                let source = buffer::LiteralSource {
                    raw,
                    display,
                    hidden: self
                        .comment_links
                        .get(&line)
                        .map_or(&[][..], |links| links.hidden.as_slice()),
                };
                buffer::LiteralProjector::new(
                    self.projection_width,
                    self.projection_options,
                    self.projection_wrapped,
                )
                .project_source_checked(&text, source, || Ok(()))
                .expect("unchecked styling projection")
            }
            _ => buffer::LiteralLine::project(&text, self.projection_width),
        };
        // Highlighting changes faces, never source geometry.
        if prepared.rows.len() == self.literal_lines[index].rows.len() {
            self.paint_changed();
            self.literal_lines.set(index, prepared);
            self.literal_styled[index] = true;
            self.literal_versions[index] = self.literal_versions[index].wrapping_add(1);
        }
    }

    fn rebuild_visibility(&mut self, screen_offset: usize) {
        self.viewport_readiness.invalidate();
        if let Some(point) = self.source_point() {
            self.cursor_visibility
                .capture_before_projection(super::cell_map::Hit {
                    byte: point.byte(),
                    affinity: point.affinity(),
                });
        }
        self.adopt_buffer_folds();
        self.visible = VisibleLines::rebuild_within(
            self.buffer.total,
            self.buffer.outline.as_ref(),
            &self.folded,
            self.zoom_extent(),
        );
        if self.projection_wrapped && !self.literal_lines.is_empty() {
            self.visible.project_counts(&self.projection_counts);
        }
        self.prepare_header_end();
        self.point = self.visible.nearest(self.point).unwrap_or(1);
        self.top = self
            .visible_row()
            .saturating_sub(screen_offset)
            .min(self.max_top());
        self.tree_projection_dirty = true;
        let opening = self.opening_line().map(|line| line - 1);
        if self.projection_window.is_some()
            && self.projection_opening.map(|(line, _)| line) != opening
        {
            self.project_viewport_window();
        }
        if self.tree.shown && !(self.external_picker_rows.is_some() && self.picker_contents_only) {
            self.refresh_companion_projection();
        }
        self.request_visible();
    }

    fn refresh_companion_projection(&mut self) {
        if !self.tree_projection_dirty {
            return;
        }
        self.tree_projection_dirty = false;
        let selected = self.tree_projection.node(self.tree.cursor);
        let previewed = self
            .tree
            .previewed
            .and_then(|entry| self.tree_projection.node(entry));
        let changed = self
            .tree_projection
            .rebuild(self.buffer.outline.as_ref(), |node| {
                self.folded.contains(&fold_key(&self.buffer.outline[node]))
            });
        self.tree_levels.clear();
        for entry in 0..self.tree_projection.count(self.buffer.outline.len()) {
            self.tree_levels
                .push(self.tree_projection.node(entry).map_or_else(
                    || {
                        self.buffer
                            .outline
                            .first()
                            .map_or_default(|symbol| symbol.depth)
                    },
                    |node| self.buffer.outline[node].depth,
                ));
        }
        self.tree.range_end = self.tree_levels.len();
        self.tree.cursor = selected.map_or_default(|node| self.tree_projection.entry(node));
        self.tree.previewed = previewed.map(|node| self.tree_projection.entry(node));
        self.tree.top = self.tree.top.min(self.tree.cursor);
        if changed {
            self.outline_generation += 1;
        }
        self.refresh_tree_search();
    }

    fn reveal_line(&mut self, line: usize) {
        if self.visible.row_of(line).is_some() {
            return;
        }
        if let Some((start, end)) = self.zoom_extent()
            && (line < start || line > end)
        {
            self.zoom = None;
            self.zoom_pending = None;
        }
        let before = self.folded.clone();
        self.folded.retain(|key| {
            fold_symbols(&self.buffer.outline, *key)
                .all(|(_, symbol)| line <= symbol.line || line > symbol.end_line)
        });
        let after = self.folded.clone();
        if let Some(search) = self.search_mut() {
            search.layout.undo.record(&before, &after, 0);
        }
        if let Some(picker) = &mut self.picker {
            picker.layout.undo.record(&before, &after, 0);
        }
        self.rebuild_visibility(0);
    }

    fn set_fold(&mut self, index: usize, fold: Option<bool>) {
        let Some(symbol) = self.buffer.outline.get(index) else {
            return;
        };
        let folded = fold.unwrap_or(!self.folded.contains(&fold_key(symbol)));
        self.absolute_folds(std::iter::once((index, folded)));
    }

    /// Canonical absolute assignments shared by native commands and effects.
    fn absolute_folds(&mut self, assignments: impl IntoIterator<Item = (usize, bool)>) {
        super::cursor_dispatch::capture_projection(self);
        let screen_offset = self.visible_row().saturating_sub(self.top);
        let mut changed = false;
        for (index, folded) in assignments {
            let Some(symbol) = self.buffer.outline.get(index) else {
                continue;
            };
            let key = fold_key(symbol);
            if symbol.end_line <= symbol.line || folded == self.folded.contains(&key) {
                continue;
            }
            if folded {
                self.folded.insert(key);
                if self.point > symbol.line && self.point <= symbol.end_line {
                    self.point = symbol.line;
                }
            } else {
                self.folded.remove(&key);
            }
            changed = true;
        }
        if changed {
            self.rebuild_visibility(screen_offset);
        }
    }

    #[cfg(test)]
    pub(in crate::tui) fn set_fold_for_test(&mut self, index: usize, folded: bool) {
        self.set_fold(index, Some(folded));
    }

    pub(super) fn fold_depth(&mut self, command: ViewCommand) {
        let range = self.entry_range();
        let top = range
            .clone()
            .map(|node| self.buffer.outline[node].depth)
            .min()
            .unwrap_or(0);
        let headings: Vec<_> = range
            .clone()
            .map(|node| {
                let symbol = &self.buffer.outline[node];
                (fold_key(symbol), symbol.depth - top + 1)
            })
            .collect();
        let folds = fold_depth_plan(&headings, &self.folded, command);
        for node in range.clone() {
            self.folded.remove(&fold_key(&self.buffer.outline[node]));
        }
        for node in range {
            let symbol = &self.buffer.outline[node];
            let key = fold_key(symbol);
            if folds.contains(&key) && symbol.end_line > symbol.line {
                self.folded.insert(key);
            }
        }
        self.rebuild_visibility(self.visible_row().saturating_sub(self.top));
    }

    /// `M-<right>` and `M-<left>`: fold or unfold every symbol nested in the
    /// symbol at point, at every depth, leaving that symbol open. A top-level
    /// symbol with nothing nested in it, or point outside every symbol,
    /// applies to every symbol in the current narrowed range. Returns false
    /// when a nested symbol has nothing nested in it.
    fn set_child_folds(&mut self, fold: bool) -> bool {
        super::cursor_dispatch::capture_projection(self);
        let index = self.current_symbol_index();
        let scope = self.entry_range();
        let screen_offset = self.visible_row().saturating_sub(self.top);
        let mut changed = false;
        let applicable = fold_children(
            self.buffer.outline.as_ref(),
            index,
            fold,
            |index| scope.contains(&index),
            |key, fold| {
                changed |= if fold {
                    self.folded.insert(key)
                } else {
                    self.folded.remove(&key)
                };
            },
        );
        if !applicable {
            return false;
        }
        if !changed {
            return true;
        }
        if fold {
            // Point inside a folded symbol moves to its first line, as a
            // single fold does.
            let point = self.point;
            if let Some(symbol) = self
                .folded
                .keys()
                .flat_map(|key| fold_symbols(&self.buffer.outline, *key).map(|(_, symbol)| symbol))
                .filter(|symbol| point > symbol.line && point <= symbol.end_line)
                .min_by_key(|symbol| symbol.line)
            {
                self.point = symbol.line;
            }
        }
        self.rebuild_visibility(screen_offset);
        true
    }

    fn zoom_to(&mut self, index: usize) {
        if index < self.buffer.outline.len() {
            self.cursor_visibility.explicit_motion();
            self.visual_point = None;
            self.push_mark(self.current_mark());
            self.narrow_to_symbol(index);
        }
    }

    /// Narrow to symbol `index` with point on its first line.
    fn narrow_to_symbol(&mut self, index: usize) {
        let line = self.buffer.outline[index].line;
        self.point = line;
        self.zoom = Some(index);
        self.zoom_pending = None;
        self.folded.retain(|key| {
            fold_symbols(&self.buffer.outline, *key)
                .all(|(_, symbol)| line <= symbol.line || line > symbol.end_line)
        });
        self.rebuild_visibility(0);
    }

    /// Narrow a newly opened view to the symbol `--zoom` names, waiting in
    /// its worker for the outline. The selection is the printed one
    /// ([`select_symbol`]); no mark is pushed, as the view has no earlier
    /// position.
    pub(super) fn zoom_to_target(
        &mut self,
        target: &crate::navigation_target::JumpTarget,
        permit: &WorkerPermit,
    ) -> Result<(), String> {
        if !self.outline_ready {
            // A name resolves from the items around it, so narrowing need
            // not wait for the whole outline, which still arrives for the
            // header and tree.
            let stage = crate::event_trace::stage("bounded target");
            let bounded = crate::target_selection::select_bounded_symbol(
                self.buffer.major_mode,
                &self.buffer.source,
                target,
            );
            drop(stage);
            if let Some(selected) = bounded {
                let (mut symbols, index) = selected?;
                let symbol = symbols.swap_remove(index);
                self.point = symbol.line;
                self.zoom = None;
                self.zoom_pending = Some(symbol);
                self.rebuild_visibility(0);
                self.request_visible();
                return Ok(());
            }
        }
        let stage = crate::event_trace::stage("outline wait");
        self.wait_in_worker(permit, "source outline", |view| view.outline_ready)?;
        drop(stage);
        let index = select_symbol(
            self.buffer.major_mode,
            &self.buffer.outline,
            target,
            self.buffer.total,
        )?;
        self.narrow_to_symbol(index);
        self.request_visible();
        Ok(())
    }

    fn widen_zoom(&mut self) {
        if self.zoom.take().is_some() | self.zoom_pending.take().is_some() {
            let offset = self.visible_row().saturating_sub(self.top);
            self.rebuild_visibility(offset);
        }
    }

    /// The symbol tree, for movement.
    fn symbol_tree(&mut self) -> TreeWindow<'_> {
        let height = self.tree_rows();
        self.tree.range_end = self.tree_levels.len();
        TreeWindow {
            tree: &mut self.tree,
            entries: &self.tree_levels,
            height,
        }
    }

    fn select_current_symbol(&mut self) {
        self.tree.cursor = super::window::CompanionView::contents_entry(self).unwrap_or(0);
        self.symbol_tree().keep_point_visible();
    }

    fn tree_rows(&self) -> usize {
        let layout = self.frame_layout();
        layout
            .companion
            .map_or(layout.rects.body.height, |tree| tree.body.height)
    }

    fn start_tree_search(&mut self, reverse: bool) {
        self.tree.query_ready();
        self.set_tree_search(Some(SourceTreeSearch {
            query: String::new(),
            input_cursor: 0,
            matches: Vec::new(),
            selected: 0,
            origin_cursor: self.tree.cursor,
            origin_top: self.tree.top,
            direction: if reverse { -1 } else { 1 },
        }));
        self.symbol_tree().keep_point_visible();
    }

    fn refresh_tree_search(&mut self) {
        if self.tree_search().is_none() {
            self.tree_label_work.cancel();
            return;
        }
        self.tree.query_changed();
        let key = SourceLabelKey(Arc::downgrade(&self.buffer.outline));
        if self.tree_label_identity.as_ref() == Some(&key)
            && self
                .tree_labels
                .complete_for((0, 0, 0, None), self.buffer.outline.len())
        {
            self.refresh_tree_search_matches(true, None)
                .expect("interactive tree search cannot be cancelled");
        } else if !self.tree_label_work.request(SourceLabelSnapshot {
            key,
            symbols: self.buffer.outline.clone(),
            #[cfg(test)]
            gate: self.tree_label_gate.clone(),
        }) {
            self.tree.query_failed();
        }
    }

    fn poll_tree_labels(&mut self) -> bool {
        use super::outline_tree::TreeLabelResult;
        if !self.tree_label_work.pending() {
            return false;
        }
        let key = SourceLabelKey(Arc::downgrade(&self.buffer.outline));
        match self.tree_label_work.poll(&key) {
            TreeLabelResult::Pending => false,
            TreeLabelResult::Ready(labels) => {
                self.install_tree_labels(key, labels);
                if self.tree_search().is_some() {
                    self.refresh_tree_search_matches(true, None)
                        .expect("interactive tree search cannot be cancelled");
                }
                true
            }
            TreeLabelResult::Stale => {
                self.refresh_tree_search();
                true
            }
            TreeLabelResult::Failed(error) => {
                self.tree.query_failed();
                self.echo_message = Some(format!("Tree search: {error}").into());
                true
            }
        }
    }

    fn install_tree_labels(&mut self, key: SourceLabelKey, labels: Retired<Vec<String>>) {
        self.tree_labels
            .install_complete((0, 0, 0, None), labels.into_inner());
        self.tree_label_identity = Some(key);
    }

    #[cfg(test)]
    fn wait_tree_labels(&mut self) {
        if self.tree_label_work.pending() {
            self.tree_label_work.wait_ready();
            self.poll_tree_labels();
        }
    }

    fn refresh_tree_search_matches(
        &mut self,
        preview: bool,
        permit: Option<&super::async_open::WorkerPermit>,
    ) -> Result<(), String> {
        if self.tree_search().is_none() {
            return Ok(());
        }
        if let Some(permit) = permit {
            let key = SourceLabelKey(Arc::downgrade(&self.buffer.outline));
            if self.tree_label_identity.as_ref() != Some(&key)
                || !self
                    .tree_labels
                    .complete_for((0, 0, 0, None), self.buffer.outline.len())
            {
                let snapshot = SourceLabelSnapshot {
                    key: key.clone(),
                    symbols: self.buffer.outline.clone(),
                    #[cfg(test)]
                    gate: self.tree_label_gate.clone(),
                };
                let labels = super::outline_tree::TreeLabelSnapshot::prepare(snapshot, permit)?;
                self.tree_label_work.cancel();
                self.install_tree_labels(key, labels);
            }
        }
        let Some(search) = self.tree_search() else {
            return Ok(());
        };
        let origin = search.origin_cursor;
        let range = 0..self.tree_levels.len();
        let ready = self.tree.search_ready();
        let Some(search) = &mut self.tree.search else {
            return Ok(());
        };
        let entries = SourceTreeEntries {
            symbols: self.buffer.outline.as_ref(),
            projection: &self.tree_projection,
            lines: &self.tree_lines,
            labels: &self.tree_labels,
            ready,
            folded: &self.folded,
        };
        if let Some(permit) = permit {
            search.refresh_checked(&entries, range, origin, true, || permit.check())?;
        } else {
            search.refresh(&entries, range, origin, true);
        }
        let selected = search.matches.get(search.selected).copied();
        self.tree.query_ready();
        if preview && let Some(index) = selected {
            self.select_tree_match(index);
        }
        Ok(())
    }

    fn step_tree_search(&mut self, amount: isize, wrap: bool) {
        if !self.tree.search_ready() {
            return;
        }
        if let Some(search) = self.tree_search_mut()
            && search.step(amount, wrap)
        {
            let index = search.matches[search.selected];
            self.select_tree_match(index);
        }
    }

    fn tree_search_endpoint(&mut self, last: bool) {
        if !self.tree.search_ready() {
            return;
        }
        let index = {
            let Some(search) = self.tree_search_mut() else {
                return;
            };
            if !search.select_endpoint(last) {
                return;
            }
            search.matches.get(search.selected).copied()
        };
        if let Some(index) = index {
            self.select_tree_match(index);
        }
    }

    /// A tree search's match: selected, and placed as a jump places it.
    fn select_tree_match(&mut self, index: usize) {
        self.tree.cursor = index;
        self.symbol_tree().place_jump();
    }

    /// The header's breadcrumb as it would be drawn now.
    #[cfg(test)]
    fn header_segments(&mut self, now: Instant) -> Vec<(usize, usize, String)> {
        self.with_header(|header, view| {
            header.refresh(view, now);
            header.segments().to_vec()
        })
    }

    fn current_symbol_index(&self) -> Option<usize> {
        self.symbol_index_at(self.point)
    }

    fn symbol_index_at(&self, line: usize) -> Option<usize> {
        self.buffer
            .outline_at_line
            .get(line)
            .copied()
            .filter(|index| *index != usize::MAX)
    }

    /// The link under the pointer in local input coordinates, if any.
    fn link_hit_at(&self, mouse: crossterm::event::MouseEvent) -> Option<&LinkHit> {
        Self::link_hit_at_in(&self.visible_links, mouse)
    }

    fn link_hit_at_in(
        visible_links: &[LinkHit],
        mouse: crossterm::event::MouseEvent,
    ) -> Option<&LinkHit> {
        visible_links.iter().find(|hit| {
            hit.row == mouse.row as usize && (hit.start..hit.end).contains(&(mouse.column as usize))
        })
    }

    /// The one hover update: the link under the pointer (or none) is
    /// highlighted and its target, which a labelled link hides, echoed.
    /// Motion and clicks both call it.
    fn update_hover(&mut self, mouse: crossterm::event::MouseEvent) -> bool {
        let fact = Self::link_hit_at_in(&self.visible_links, mouse).map(|hit| buffer::HoverFact {
            span: (hit.row, hit.start, hit.end),
            target: &hit.target,
            anchor: false,
            card: false,
        });
        buffer::HoverState {
            link: &mut self.hovered_link,
            header: &mut self.header,
            echo: &mut self.echo_message,
        }
        .update(fact, buffer::HoverMiss::OnlyWhenHovered)
    }

    /// Drop the hover once the text moves under the pointer, and its echoed
    /// target unless a later message has replaced it.
    fn clear_hover(&mut self) -> bool {
        let Some((row, start, end)) = self.hovered_link else {
            return false;
        };
        let echoed = self.visible_links.iter().any(|hit| {
            (hit.row, hit.start, hit.end) == (row, start, end)
                && self.echo_message.as_deref() == Some(hit.target.as_str())
        });
        buffer::HoverState {
            link: &mut self.hovered_link,
            header: &mut self.header,
            echo: &mut self.echo_message,
        }
        .leave(echoed)
    }

    fn header_mouse(
        &mut self,
        mouse: crossterm::event::MouseEvent,
        region: Option<super::window::InputRegion>,
    ) -> bool {
        let position = region
            .and_then(|region| region.content_offset(mouse.column as usize, mouse.row as usize));
        if position.is_none() {
            if mouse.kind == MouseEventKind::Moved {
                self.header.set_hover(None);
            }
            return false;
        }
        let hit = self.header.hit(position.unwrap().0);
        match mouse.kind {
            MouseEventKind::Moved => {
                self.header.set_hover(hit);
                true
            }
            MouseEventKind::Down(MouseButton::Left) => {
                if let Some(line) = hit {
                    self.set_tree_only(false);
                    self.jump_to(line);
                }
                true
            }
            _ => false,
        }
    }

    fn accept_tree(&mut self) {
        super::window::synchronize_companion(self);
        super::window::focus_companion(self, false, false);
    }

    fn picker_rows(&self) -> usize {
        self.picker_rows_for_height(self.height)
    }

    fn picker_rows_for_height(&self, height: usize) -> usize {
        super::window::ResponsivePolicy::candidate_rows(height, self.picker_capacity())
    }

    fn picker_capacity(&self) -> super::window::CandidateCapacity {
        use super::window::CandidateCapacity;
        if self.external_picker_rows.is_some() {
            return CandidateCapacity::Exact(0);
        }
        if self.picker.is_some() {
            CandidateCapacity::NativeOutline
        } else if self.search().is_some() {
            CandidateCapacity::LineMatches
        } else {
            CandidateCapacity::Exact(0)
        }
    }

    fn current_mark(&self) -> SourceMark {
        SourceMark {
            exact: self.source_point(),
            line: self.point,
            column: self.editor_column(),
            screen_offset: self.visible_row().saturating_sub(self.top),
        }
    }

    fn push_mark(&mut self, mark: SourceMark) {
        self.buffer.marks.insert(mark);
    }

    pub(super) fn record_link_landing(&mut self) {
        self.record_landing_mark();
        let line = self.source_line(self.point);
        let needle = self.landing_target.as_deref().and_then(|target| {
            super::regex_link_match(target, std::iter::once(line.as_str()))
                .or_else(|| super::link_target_needle(target))
                .filter(|needle| line.contains(needle))
        });
        // With a known column the pulse covers the needle there, not its
        // first occurrence on the line.
        self.link_flash = Some(
            super::LinkPulse::new(self.point, needle.unwrap_or_default())
                .at(self.landing_column.map(|column| column.saturating_sub(1))),
        );
    }

    pub(super) fn pulse_current_line(&mut self) {
        self.link_flash = Some(super::LinkPulse::new(self.point, String::new()));
    }

    pub(super) fn record_landing_mark(&mut self) {
        let mark = self.current_mark();
        self.push_mark(mark.clone());
        self.link_landing = Some(mark);
    }

    pub(super) fn hovering_link(&self) -> bool {
        self.hovered_link.is_some() || self.header.hover().is_some()
    }

    #[cfg(test)]
    pub(super) fn record_link_origin(&mut self) {
        self.push_mark(self.current_mark());
    }

    fn fold_layout(&self) -> FoldLayout {
        FoldLayout {
            top: self.top_mark().unwrap_or_else(|| self.mark()),
            undo: Default::default(),
            zoom: self.zoom,
        }
    }

    /// Undo a cancelled preview: the folds and zoom it opened, then point.
    fn restore_origin(&mut self, mut layout: FoldLayout, mark: SourceMark) {
        self.refresh_buffer_state();
        let before = self.folded.clone();
        layout.undo.undo(&mut self.folded, 0);
        if before != self.folded || layout.zoom != self.zoom {
            self.zoom = layout.zoom;
            self.rebuild_visibility(mark.screen_offset);
        }
        self.restore_mark(mark);
        self.top = self
            .row_for_source_mark(layout.top)
            .unwrap_or(self.top)
            .min(self.max_top());
    }

    fn restore_mark(&mut self, mark: SourceMark) {
        self.cursor_visibility.explicit_motion();
        self.visual_point = None;
        self.point = mark.line.clamp(1, self.buffer.total.max(1));
        if let Some(position) = mark
            .exact
            .as_ref()
            .filter(|position| position.belongs_to(&self.buffer.resource))
        {
            self.point_column = Some((self.point, mark.column));
            self.point_position = Some(position.clone());
        } else {
            self.set_source_column(self.point, mark.column);
        }
        self.sync_point_part();
        self.reveal_line(self.point);
        // A mark saved in a taller view keeps point on screen in a picker preview.
        let screen_offset = mark.screen_offset.min(self.viewport().saturating_sub(1));
        self.top = self
            .visible_row()
            .saturating_sub(screen_offset)
            .min(self.max_top());
        self.request_visible();
    }

    /// `g`, `G` (and `g s`, `g e`): to an edge of the visible lines, leaving
    /// a mark where point was.
    fn edge_with_mark(&mut self, edge: Move) {
        if self.visible.len == 0 {
            return;
        }
        let mark = self.current_mark();
        self.apply_move(edge);
        if (self.point, self.editor_column()) != (mark.line, mark.column) {
            self.push_mark(mark);
        }
    }

    /// Point to `line`, shown, leaving a mark where it was; the caller
    /// places the window.
    fn show_line_with_mark(&mut self, line: usize) {
        if line.clamp(1, self.buffer.total.max(1)) != self.point || self.editor_column() != 1 {
            self.push_mark(self.current_mark());
        }
        self.show_line(line);
    }

    fn jump_to(&mut self, line: usize) {
        self.show_line_with_mark(line);
        self.place_source_jump();
    }

    fn source_line(&self, line: usize) -> String {
        let Some(&start) = self.buffer.line_starts.get(line.saturating_sub(1)) else {
            return String::new();
        };
        let end = self
            .line_starts
            .get(line)
            .copied()
            .unwrap_or(self.buffer.source.len());
        String::from_utf8_lossy(&self.buffer.source[start..end])
            .trim_end_matches(['\r', '\n'])
            .chars()
            .map(|ch| {
                if ch == '\t' {
                    ' '
                } else if ch.is_control() {
                    '�'
                } else {
                    ch
                }
            })
            .collect()
    }

    fn source_line_text(&self, line: usize) -> std::borrow::Cow<'_, str> {
        let Some(&start) = self.buffer.line_starts.get(line.saturating_sub(1)) else {
            return std::borrow::Cow::Borrowed("");
        };
        let end = self
            .line_starts
            .get(line)
            .copied()
            .unwrap_or(self.buffer.source.len());
        String::from_utf8_lossy(&self.buffer.source[start..end])
    }

    /// Build one generic producer projection for a clipped source row. The
    /// occurrence arena retains only numeric spans from this temporary value.
    fn search_projection(&self, line: usize) -> buffer::LiteralLine {
        let display = self.source_line_text(line);
        let display = display.trim_end_matches(['\r', '\n']);
        // Invalid raw UTF-8 has no cursor authority, but its sanitized display
        // remains searchable, as in initial literal preparation.
        let raw = self
            .buffer
            .resource
            .text()
            .ok()
            .and_then(|text| {
                let start = *self.buffer.line_starts.get(line.saturating_sub(1))?;
                let end = self
                    .buffer
                    .line_starts
                    .get(line)
                    .copied()
                    .unwrap_or(text.len());
                text.get(start..end)
            })
            .unwrap_or("");
        let syntax = self
            .buffer
            .comment_link_syntax
            .filter(|_| may_hold_link(display.as_bytes()));
        let mut projector = buffer::LiteralProjector::new(
            self.width.max(1),
            super::line_layout::WrapOptions::CHARACTER,
            true,
        );
        CommentLinks::project_line(&mut projector, display, raw, syntax, || Ok(()))
            .expect("unchecked search projection")
            .0
    }

    fn ensure_search_projection(&mut self, line: usize) {
        let width = self.width.max(1);
        if self
            .search_projection_cache
            .as_ref()
            .is_some_and(|(cached_line, cached_width, _)| {
                *cached_line == line && *cached_width == width
            })
        {
            return;
        }
        self.search_projection_cache = Some((line, width, self.search_projection(line)));
    }

    /// The comment links of a source line laid out from display column 0,
    /// cached per line. Lines without `[[` or `http` never reach the parser.
    fn comment_link_line(&mut self, line: usize) -> Option<&CommentLinks> {
        if self.buffer.comment_link_syntax.is_none() || !self.buffer.may_hold_link(line) {
            return None;
        }
        if !self.comment_links.contains_key(&line) {
            let links = CommentLinks::parse_with_syntax(
                &self.source_line_text(line),
                0,
                self.buffer.comment_link_syntax,
            );
            self.comment_links.insert(line, links);
        }
        self.comment_links
            .get(&line)
            .filter(|links| !links.is_empty())
    }

    pub(super) fn take_pending_link(&mut self) -> Option<(String, bool)> {
        self.pending_link.take()
    }

    pub(super) fn link_path(&self) -> &std::path::Path {
        &self.buffer.path
    }

    pub(super) fn xref_context(&self) -> XrefContext {
        let column = self
            .point_column
            .filter(|(line, _)| *line == self.point)
            .map(|(_, column)| column)
            .or_else(|| self.source_point().map(|_| self.editor_column()));
        // Point's byte: the line start plus the column's characters, each
        // invalid UTF-8 run counting as the one character the displayed
        // line shows for it.
        let point_byte = column.and_then(|column| {
            let start = *self.buffer.line_starts.get(self.point.checked_sub(1)?)?;
            let line = &self.buffer.source[start..];
            let line = &line[..line
                .iter()
                .position(|byte| *byte == b'\n')
                .unwrap_or(line.len())];
            Some(start + char_offset(line, column.saturating_sub(1)))
        });
        XrefContext {
            path: self.buffer.path.clone(),
            line: self.point,
            column,
            text: self.source_line(self.point),
            source: self.buffer.source.clone(),
            point_byte,
        }
    }

    pub(super) fn set_echo_message(&mut self, status: String) {
        self.echo_message = Some(status.into());
    }

    pub(super) fn clear_echo_message(&mut self) {
        self.echo_message = None;
    }

    pub(super) fn echo_message(&self) -> Option<&str> {
        self.echo().map(|(text, _)| text)
    }

    /// The echo-area text with how the logger treats it; a load error is an
    /// ordinary message.
    pub(super) fn echo(&self) -> Option<(&str, EchoKind)> {
        match &self.echo_message {
            Some(echo) => Some((&**echo, echo.kind())),
            None => self.error.as_deref().map(|text| (text, EchoKind::Logged)),
        }
    }

    #[cfg(test)]
    fn colored_source_line(&self, line: usize) -> String {
        let index = line.saturating_sub(1);
        self.cache
            .get(&(index / CHUNK))
            .and_then(|rows| rows.get(index % CHUNK))
            .cloned()
            .unwrap_or_else(|| self.source_line(line))
    }

    /// A result-list row for `line` whose text starts at display column
    /// `origin`, with comment links drawn as the view draws them, and their
    /// hits at `row`, `marker` columns further right.
    fn list_source_line<'a>(
        &'a self,
        line: usize,
        origin: usize,
        row: usize,
        marker: usize,
        styled_rows: &'a mut IndexMap<StyledSourceRow>,
    ) -> (std::borrow::Cow<'a, str>, Vec<LinkHit>) {
        if self.buffer.comment_link_syntax.is_none() || !self.buffer.may_hold_link(line) {
            let index = line.saturating_sub(1);
            if let Some(text) = self
                .cache
                .get(&(index / CHUNK))
                .and_then(|rows| rows.get(index % CHUNK))
            {
                return (std::borrow::Cow::Borrowed(text), Vec::new());
            }
            if self.search_identity_fact(line) == Some(true) {
                return (
                    std::borrow::Cow::Borrowed(self.source_line_bytes(index)),
                    Vec::new(),
                );
            }
            return (std::borrow::Cow::Owned(self.source_line(line)), Vec::new());
        }
        let styled = styled_rows.entry(line).or_insert_with(|| {
            let raw = self.source_line_text(line);
            let raw = raw.trim_end_matches(['\r', '\n']);
            let links =
                CommentLinks::parse_with_syntax(raw, origin, self.buffer.comment_link_syntax);
            let index = line.saturating_sub(1);
            let text = links.style(
                self.cache
                    .get(&(index / CHUNK))
                    .and_then(|rows| rows.get(index % CHUNK))
                    .map_or(raw, String::as_str),
            );
            StyledSourceRow { text, links }
        });
        (
            std::borrow::Cow::Borrowed(&styled.text),
            styled.links.hits(row, marker).collect(),
        )
    }

    fn visible_mark_chunks(&self) -> Vec<usize> {
        let rows = self.picker_rows();
        if let Some(search) = self.search() {
            let count = search.occurrences.occurrences.len();
            let first = first_visible_match(count, search.occurrences.selected, rows);
            (first..count.min(first + rows))
                .filter_map(|index| search.occurrences.at(index))
                .map(|occurrence| occurrence.row.saturating_sub(1) / CHUNK)
                .collect()
        } else {
            Vec::new()
        }
    }

    fn search_identity_for_row(&self, line: usize, raw: &str, links: &CommentLinks) -> bool {
        let index = line.saturating_sub(1);
        let Some(fact) = self.buffer.search_identity.get(index) else {
            return false;
        };
        let cached = fact.load(std::sync::atomic::Ordering::Relaxed);
        if cached != 0 {
            return cached == 1;
        }
        let raw = raw.trim_end_matches(['\r', '\n']);
        let identity = std::sync::Arc::ptr_eq(&self.buffer.resource.bytes, &self.buffer.source)
            && links.is_empty()
            && !raw.contains('\t')
            && !raw.chars().any(char::is_control);
        fact.store(
            if identity { 1 } else { 2 },
            std::sync::atomic::Ordering::Relaxed,
        );
        identity
    }

    fn search_identity_fact(&self, line: usize) -> Option<bool> {
        let fact = self.buffer.search_identity.get(line.checked_sub(1)?)?;
        match fact.load(std::sync::atomic::Ordering::Relaxed) {
            0 => None,
            1 => Some(true),
            _ => Some(false),
        }
    }

    fn search_row_range(&self) -> std::ops::Range<usize> {
        let (from, to) = self.zoom_extent().unwrap_or((1, self.buffer.total));
        from..to.min(self.buffer.total).saturating_add(1)
    }

    fn symbol_candidates(
        &self,
        query: &str,
        permit: Option<&WorkerPermit>,
    ) -> Result<Vec<usize>, String> {
        let matcher = Orderless::new(query);
        let mut matches = Vec::new();
        for (index, symbol) in self.buffer.outline.iter().enumerate() {
            if let Some(permit) = permit {
                permit.check()?;
            }
            if matcher.matches(&symbol.qualified) {
                matches.push(index);
            }
        }
        Ok(matches)
    }

    fn refresh_search(&mut self) {
        let Some(search) = self.search() else { return };
        if search.query.is_empty() {
            let origin = search.origin.clone();
            let layout = search.layout.clone();
            let search = self.search_mut().unwrap();
            let old = (
                std::mem::take(&mut search.session.occurrences),
                std::mem::take(&mut search.matches),
                search.session.selected_anchors.take(),
            );
            drop(Retired::new(old));
            self.queue_search_restore(layout, origin);
            return;
        }
        let anchor = search
            .occurrences
            .selected()
            .map(|hit| (hit.row, hit.start))
            .unwrap_or((self.point, usize::MAX));
        let query = super::search_worker::Query {
            query: search.query.clone(),
            input_cursor: search.input_cursor,
            direction: search.direction,
            origin: search.session.origin.clone(),
            anchor,
            purpose: super::search_ui::RebuildPurpose::QueryEdit,
        };
        self.search_generation = self.search_generation.wrapping_add(1);
        let search = self.search_mut().unwrap();
        let old = (
            std::mem::take(&mut search.session.occurrences),
            std::mem::take(&mut search.matches),
        );
        drop(Retired::new(old));
        let capture = self.search_capture();
        self.search_work
            .get_or_insert_with(|| Box::new(super::search_worker::SearchWork::new()))
            .query(capture, query);
    }

    pub(in crate::tui) fn search_work_generation(&self) -> u64 {
        self.search_generation
    }

    pub(in crate::tui) fn search_work_pending(&self) -> bool {
        self.search_work.as_ref().is_some_and(|work| work.pending())
    }

    pub(super) fn poll_search_work(&mut self) -> bool {
        // A reflow result owns the map that search fold visibility references.
        // Its adoption changes projection_generation before this result is checked.
        if self.projection_job.is_some() {
            return false;
        }
        let mut changed = false;
        while let Some(result) = self.search_work.as_mut().and_then(|work| work.poll()) {
            crate::event_trace::record_work(
                crate::event_trace::WorkKind::Collected,
                crate::wake::SOURCE_RESULTS,
            );
            match result {
                crate::worker::Latest::Stale(_) => continue,
                crate::worker::Latest::Current(Err(error)) => {
                    if self.search().is_some() {
                        self.error = Some(error);
                    }
                    changed = true;
                }
                crate::worker::Latest::Current(Ok(completion)) => {
                    if !completion.source.current(self) {
                        let restore = completion
                            .source
                            .generation_matches(self)
                            .then(|| completion.source.restore.clone())
                            .flatten();
                        drop(completion.source);
                        if let Some(restore) = restore {
                            self.queue_search_restore(restore.layout, restore.mark);
                        } else if self.search().is_some() {
                            self.refresh_search();
                        }
                        continue;
                    }
                    let restore = completion.source.restore.clone();
                    drop(completion.source);
                    let publication = completion.publication.into_inner();
                    if let Some(reveal) = publication.reveal
                        && !self.install_search_reveal(reveal)
                    {
                        self.refresh_search();
                        continue;
                    }
                    if let Some(restore) = restore {
                        let old_undo = self
                            .search_mut()
                            .map(|search| std::mem::take(&mut search.layout.undo));
                        drop(Retired::new(old_undo));
                        self.point = restore.mark.line.clamp(1, self.buffer.total.max(1));
                        self.point_column = Some((self.point, restore.mark.column));
                        self.point_position = restore.mark.exact.clone();
                        self.visual_point = None;
                        self.point_part = None;
                        self.cursor_visibility.explicit_motion();
                        if let Some(position) = restore.mark.exact {
                            self.install_source_anchor(super::cell_map::Hit {
                                byte: position.byte(),
                                affinity: position.affinity(),
                            });
                        }
                        self.top = self
                            .row_for_source_mark(restore.layout.top)
                            .unwrap_or(self.top)
                            .min(self.max_top());
                        self.request_visible();
                        changed = true;
                        continue;
                    }
                    if let Some(session) = publication.session {
                        let search = self.search_mut().unwrap();
                        let old = (
                            std::mem::replace(&mut search.session, session),
                            std::mem::replace(
                                &mut search.matches,
                                publication.matches.unwrap_or_default(),
                            ),
                        );
                        drop(Retired::new(old));
                        search.rebase_if_wrapped();
                    } else {
                        self.search_mut().unwrap().session.selected_anchors = publication.anchors;
                    }
                    if let Some(selected) = publication.selected
                        && let Some(crate::position::SnapshotPosition::Literal(position)) = self
                            .search()
                            .and_then(|search| search.session.selected_endpoint())
                            .cloned()
                    {
                        self.point = selected.row;
                        if self.install_source_anchor(super::cell_map::Hit {
                            byte: position.byte(),
                            affinity: position.affinity(),
                        }) {
                            self.cursor_visibility.explicit_motion();
                            self.center_point(false);
                        }
                    }
                    self.request_visible();
                    changed = true;
                }
            }
        }
        changed
    }

    #[cfg(test)]
    pub(in crate::tui) fn wait_for_search_work(&mut self) {
        let deadline = Instant::now() + std::time::Duration::from_secs(10);
        while self.search_work_pending() {
            self.poll();
            assert!(
                Instant::now() < deadline,
                "source search worker did not finish"
            );
            std::thread::yield_now();
        }
    }

    fn preview_search(&mut self) {
        let Some(search) = self.search() else { return };
        let Some(selected) = search.occurrences.selected() else {
            return;
        };
        let direction = search.direction;
        if self.visible.row_of(selected.row).is_some() {
            let source_start = self
                .buffer
                .line_starts
                .get(selected.row.saturating_sub(1))
                .copied();
            let literal = self.literal_lines.get(selected.row.saturating_sub(1));
            let identity = self.search_identity_fact(selected.row) == Some(true);
            let anchors = source_start.and_then(|source_start| {
                if !identity && literal.is_none() {
                    return None;
                }
                let text = if identity {
                    self.source_line_bytes(selected.row - 1)
                        .trim_end_matches(['\r', '\n'])
                } else {
                    literal?.plain.as_str()
                };
                let producer = SourceSearchProducer {
                    text: std::borrow::Cow::Borrowed(text),
                    literal,
                    resource: &self.buffer.resource,
                    source_start,
                    identity,
                };
                super::search_ui::prove_text_occurrence(&producer, selected)
            });
            if let Some(anchors) = anchors {
                let endpoint = if direction < 0 {
                    &anchors.0
                } else {
                    &anchors.1
                };
                if let crate::position::SnapshotPosition::Literal(position) = endpoint {
                    let hit = super::cell_map::Hit {
                        byte: position.byte(),
                        affinity: position.affinity(),
                    };
                    if self.install_source_anchor(hit) {
                        self.search_mut().unwrap().session.selected_anchors = Some(anchors);
                        self.cursor_visibility.explicit_motion();
                        self.center_point(false);
                        // Selection also exposes candidate-panel rows while
                        // the contents viewport stays on the same source line.
                        self.request_visible();
                        return;
                    }
                }
            }
        }
        self.search_generation = self.search_generation.wrapping_add(1);
        let capture = self.search_capture();
        self.search_work
            .get_or_insert_with(|| Box::new(super::search_worker::SearchWork::new()))
            .select(capture, selected, direction);
    }

    fn start_search(&mut self, reverse: bool) {
        let origin = self.current_mark();
        self.set_search(Some(SourceSearch {
            session: super::search_ui::SearchSession::new(
                String::new(),
                0,
                if reverse { -1 } else { 1 },
                origin
                    .exact
                    .clone()
                    .map(crate::position::SnapshotPosition::Literal),
            ),
            matches: Vec::new(),
            origin: origin.clone(),
            layout: self.fold_layout(),
            anchor_line: origin.line,
        }));
        if self.visible_row() >= self.top + self.viewport() {
            self.top = self
                .visible_row()
                .saturating_sub(self.viewport().saturating_sub(1));
        }
        self.request_visible();
    }

    fn step_search(&mut self, amount: isize, wrap: bool) {
        if let Some(search) = self.search_mut() {
            if !search.step(amount, wrap) {
                return;
            }
            search.rebase_if_wrapped();
        }
        self.preview_search();
    }

    fn select_search_endpoint(&mut self, last: bool) {
        let changed = self
            .search_mut()
            .is_some_and(|search| search.select_endpoint(last));
        if changed {
            if let Some(search) = self.search_mut() {
                search.rebase_if_wrapped();
            }
            self.preview_search();
        }
    }

    fn switch_search_direction(&mut self, reverse: bool) {
        let Some(search) = self.search_mut() else {
            return;
        };
        let direction = if reverse { -1 } else { 1 };
        let changed = search.search_direction(direction);
        if changed {
            if let Some(selected) = search.occurrences.selected() {
                search.anchor_line = selected.row;
            }
            self.preview_search();
        }
    }

    fn complete_selected_search_word(&mut self) {
        let Some(mut session) = self
            .search_mut()
            .map(|search| std::mem::take(&mut search.session))
        else {
            return;
        };
        let completed = {
            let mut corpus = SourceSearchRows {
                view: self,
                proof_line: None,
                permit: None,
            };
            session.complete_selected_word_from(&mut corpus)
        };
        self.search_mut().unwrap().session = session;
        if completed {
            self.refresh_search();
        }
    }

    /// Consume a resolved command for whichever source search currently owns
    /// input: line search, symbol picker, or the focused symbol tree.
    pub(in crate::tui) fn search_input_command(
        &mut self,
        command: Option<super::keymap::Command>,
        key: Option<KeyEvent>,
        paste: Option<&str>,
    ) -> bool {
        use super::keymap::Command as C;
        if self.search().is_none() && self.picker.is_none() && self.tree_search().is_none() {
            return false;
        }
        self.refresh_buffer_state();
        if command == Some(C::SearchHeadings) {
            if self.picker.is_some() {
                self.apply_symbol_picker_action(
                    super::search_ui::SearchKeyAction::EditCommand(C::InputKillAll),
                    Some(C::InputKillAll),
                    None,
                );
                return true;
            }
            return false;
        }
        let (tab_action, rows) = if self.search().is_some() {
            (
                super::search_ui::SearchTabAction::Complete,
                self.picker_rows(),
            )
        } else if self.picker.is_some() {
            (super::search_ui::SearchTabAction::Step, self.picker_rows())
        } else if self.tree_search().is_some() {
            (super::search_ui::SearchTabAction::Ignore, self.tree_rows())
        } else {
            return false;
        };
        let owner = if self.tree_search().is_some() {
            super::keymap::Mode::TreeSearch
        } else if self.picker.is_some() {
            super::keymap::Mode::HeadingSearch
        } else {
            super::keymap::Mode::Isearch
        };
        let Some(action) = super::search_ui::interpret_search_command(
            command,
            key,
            half_page(rows) as isize,
            tab_action,
        ) else {
            return false;
        };
        super::interaction_context::implementation(owner.name());
        if self.tree_search().is_some() {
            self.apply_tree_search_action(action, command, key);
            super::window::synchronize_companion(self);
        } else if self.picker.is_some() {
            self.apply_symbol_picker_action(action, command, key);
        } else {
            self.apply_line_search_action(action, command, key, paste);
        }
        true
    }

    fn apply_line_search_action(
        &mut self,
        action: super::search_ui::SearchKeyAction,
        command: Option<super::keymap::Command>,
        key: Option<KeyEvent>,
        paste: Option<&str>,
    ) {
        use super::search_ui::{SearchFinish, SearchKeyAction as A};
        match action {
            A::Recenter => self.recenter(),
            A::Cancel => {
                let mut search = self.take_search().unwrap();
                let origin = match search.session.finish(false) {
                    SearchFinish::Cancelled(Some(crate::position::SnapshotPosition::Literal(
                        position,
                    ))) => {
                        let mut origin = search.origin.clone();
                        origin.exact = Some(position);
                        origin
                    }
                    _ => search.origin.clone(),
                };
                self.queue_search_restore(search.layout.clone(), origin);
                drop(Retired::new(search));
            }
            A::Accept => {
                let mut search = self.take_search().unwrap();
                let has_matches = !search.occurrences.occurrences.is_empty();
                let boundary = search.session.selected_boundary();
                let accepted = match search.session.finish(true) {
                    SearchFinish::Accepted(Some(crate::position::SnapshotPosition::Literal(
                        position,
                    ))) => Some(position),
                    _ => None,
                };
                if let (Some(boundary), Some(position)) = (boundary, accepted) {
                    self.show_line(boundary.row);
                    self.install_source_anchor(super::cell_map::Hit {
                        byte: position.byte(),
                        affinity: position.affinity(),
                    });
                }
                let current = self.current_mark();
                let point_changed = current.line != search.origin.line
                    || current.column != search.origin.column
                    || current.exact != search.origin.exact;
                if has_matches && point_changed {
                    self.push_mark(search.origin.clone());
                } else if !has_matches {
                    self.queue_search_restore(search.layout.clone(), search.origin.clone());
                }
                self.request_visible();
                drop(Retired::new(search));
            }
            A::Direction(direction) => self.switch_search_direction(direction < 0),
            A::Endpoint(last) => self.select_search_endpoint(last),
            A::Step { amount, wrap } => self.step_search(amount, wrap),
            A::Page(amount) => self.step_search(amount, false),
            A::Complete => self.complete_selected_search_word(),
            A::Edit => {
                if let Some(key) = key
                    && self.search_mut().unwrap().edit(key) == QueryEdit::Changed
                {
                    self.refresh_search();
                }
            }
            A::EditCommand(_) => {
                let search = self.search_mut().unwrap();
                if search.session.edit_input(command, key, paste) == QueryEdit::Changed {
                    self.refresh_search();
                }
            }
            A::Ignore => {}
        }
    }

    fn apply_symbol_picker_action(
        &mut self,
        action: super::search_ui::SearchKeyAction,
        command: Option<super::keymap::Command>,
        key: Option<KeyEvent>,
    ) {
        use super::search_ui::SearchKeyAction as A;
        match action {
            A::Recenter => self.recenter(),
            A::Cancel => {
                if let Some(picker) = self.picker.take() {
                    self.restore_origin(picker.layout, picker.origin);
                }
            }
            A::Accept => {
                if let Some(picker) = self.picker.take() {
                    if picker.matches.is_empty() {
                        self.restore_origin(picker.layout, picker.origin);
                    } else {
                        if self.point != picker.origin.line {
                            self.push_mark(picker.origin);
                        }
                        self.go_to(self.point);
                    }
                }
            }
            A::Direction(direction) => {
                if let Some(picker) = self.picker.as_mut() {
                    picker.step(direction as isize, false);
                }
                self.preview_picker();
            }
            A::Endpoint(last) => {
                if self
                    .picker
                    .as_mut()
                    .is_some_and(|picker| picker.select_endpoint(last))
                {
                    self.preview_picker();
                }
            }
            A::Step { amount, wrap } => {
                if self
                    .picker
                    .as_mut()
                    .is_some_and(|picker| picker.step(amount, wrap))
                {
                    self.preview_picker();
                }
            }
            A::Page(amount) => {
                if self
                    .picker
                    .as_mut()
                    .is_some_and(|picker| picker.step(amount, false))
                {
                    self.preview_picker();
                }
            }
            A::Edit => {
                if let Some(key) = key {
                    let changed = self.picker.as_mut().is_some_and(|picker| {
                        edit_query(&mut picker.query, &mut picker.input_cursor, key)
                            == QueryEdit::Changed
                    });
                    if changed {
                        if let Some(picker) = self.picker.as_mut() {
                            picker.selected = 0;
                        }
                        self.refresh_picker();
                    }
                }
            }
            A::EditCommand(_) => {
                let changed = self.picker.as_mut().is_some_and(|picker| {
                    super::search_ui::edit_search_query(
                        &mut picker.query,
                        &mut picker.input_cursor,
                        command,
                        key,
                    ) == QueryEdit::Changed
                });
                if changed {
                    if let Some(picker) = self.picker.as_mut() {
                        picker.selected = 0;
                    }
                    self.refresh_picker();
                }
            }
            A::Complete | A::Ignore => {}
        }
    }

    fn apply_tree_search_action(
        &mut self,
        action: super::search_ui::SearchKeyAction,
        command: Option<super::keymap::Command>,
        key: Option<KeyEvent>,
    ) {
        use super::search_ui::SearchKeyAction as A;
        match action {
            A::Recenter => self.symbol_tree().recenter(),
            A::Cancel => {
                if let Some(search) = self.take_tree_search() {
                    self.tree.cursor = search.origin_cursor;
                    self.tree.top = search.origin_top;
                }
            }
            A::Accept if self.tree.search_ready() => self.set_tree_search(None),
            A::Accept => {}
            A::Direction(direction) => {
                if let Some(search) = self.tree_search_mut() {
                    search.direction = direction as isize;
                }
                self.step_tree_search(direction as isize, false);
            }
            A::Endpoint(last) => self.tree_search_endpoint(last),
            A::Step { amount, wrap } => self.step_tree_search(amount, wrap),
            A::Page(amount) => self.step_tree_search(amount, false),
            A::Edit => {
                if let Some(key) = key
                    && let Some(search) = self.tree_search_mut()
                    && edit_query(&mut search.query, &mut search.input_cursor, key)
                        == QueryEdit::Changed
                {
                    self.refresh_tree_search();
                }
            }
            A::EditCommand(_) => {
                let changed = self.tree_search_mut().is_some_and(|search| {
                    super::search_ui::edit_search_query(
                        &mut search.query,
                        &mut search.input_cursor,
                        command,
                        key,
                    ) == QueryEdit::Changed
                });
                if changed {
                    self.refresh_tree_search();
                }
            }
            A::Complete | A::Ignore => {}
        }
    }

    fn start_symbol_picker(&mut self) {
        if let Some(message) = self.no_outline_message() {
            self.echo_message = Some(message.to_owned().into());
            return;
        }
        self.picker = Some(SymbolPicker {
            query: String::new(),
            input_cursor: 0,
            matches: Vec::new(),
            selected: 0,
            origin: self.current_mark(),
            layout: self.fold_layout(),
        });
        self.refresh_picker();
    }

    /// Execute a named window command using SourceView's existing motion,
    /// search, tree and mark primitives. Shared session commands return false
    /// so their owner can handle them.
    pub(super) fn named_input_command(&mut self, command: super::keymap::Command) -> bool {
        use super::keymap::Command as C;
        match command {
            C::ToggleTree => {
                if !super::window::CompanionView::can_summon(self) {
                    return true;
                }
                return super::window::companion_command(self, command);
            }
            C::CancelTree | C::AcceptTree | C::SelectAndHideTree | C::HideTree => {
                return super::window::companion_command(self, command);
            }
            C::IsearchForward | C::IsearchReverse if self.tree_only() => {
                self.tree.recenter.reset();
                let direction = if command == C::IsearchReverse { -1 } else { 1 };
                if self.tree_search().is_some() {
                    if let Some(search) = self.tree_search_mut() {
                        search.direction = direction;
                    }
                    self.step_tree_search(direction, false);
                } else {
                    self.start_tree_search(direction < 0);
                }
                super::window::synchronize_companion(self);
                return true;
            }
            C::PageDown | C::HalfPageDown | C::HalfPageUp
                if self.tree_only() && self.tree_search().is_some() =>
            {
                self.tree.recenter.reset();
                let direction = if command == C::HalfPageUp { -1 } else { 1 };
                if !self.tree.search_ready() {
                    return true;
                }
                let rows = self.tree_rows();
                let index = {
                    let search = self.tree_search_mut().unwrap();
                    if !search.page(direction, rows) {
                        None
                    } else {
                        search.matches.get(search.selected).copied()
                    }
                };
                if let Some(index) = index {
                    self.select_tree_match(index);
                }
                super::window::synchronize_companion(self);
                return true;
            }
            _ => {}
        }
        if self.tree_only()
            && super::outline_tree::named_tree_motion(&mut self.symbol_tree(), command)
        {
            super::window::synchronize_companion(self);
            return true;
        }
        match command {
            C::IsearchForward => {
                if self.tree_only() {
                    self.start_tree_search(false);
                } else {
                    self.start_search(false);
                }
            }
            C::IsearchReverse => {
                if self.tree_only() {
                    self.start_tree_search(true);
                } else {
                    self.start_search(true);
                }
            }
            C::SearchHeadings => self.start_symbol_picker(),
            C::Recenter => {
                self.recenter();
            }
            C::PopMark => {
                if !self.pop_source_mark() {
                    self.recenter.reset();
                    return false;
                }
            }
            C::FoldEntry | C::UnfoldEntry | C::ToggleFold => {
                if self.tree_only() {
                    if let Some(node) = self.tree_projection.node(self.tree.cursor) {
                        let fold = match command {
                            C::FoldEntry => Some(true),
                            C::UnfoldEntry => Some(false),
                            _ => None,
                        };
                        self.set_fold(node, fold);
                    }
                } else if let Some(index) = self.current_symbol_index() {
                    let fold = match command {
                        C::FoldEntry => Some(true),
                        C::UnfoldEntry => Some(false),
                        _ => None,
                    };
                    self.set_fold(index, fold);
                }
            }
            C::FoldChildren | C::UnfoldChildren => {
                if !self.set_child_folds(command == C::FoldChildren) {
                    self.echo_message = Some("No nested symbols".to_owned().into());
                }
            }
            C::PageDown | C::HalfPageDown | C::HalfPageUp
                if self.search().is_some() || self.picker.is_some() =>
            {
                let direction = if command == C::HalfPageUp { -1 } else { 1 };
                let rows = self.picker_rows();
                let moved = if let Some(search) = self.search_mut() {
                    let moved = search.page(direction, rows);
                    if moved {
                        search.rebase_if_wrapped();
                    }
                    moved
                } else if let Some(picker) = self.picker.as_mut() {
                    picker.page(direction, rows)
                } else {
                    false
                };
                if moved {
                    if self.search().is_some() {
                        self.preview_search();
                    } else {
                        self.preview_picker();
                    }
                }
            }
            C::NextSibling => {
                self.sibling_entry(true);
            }
            C::PreviousSibling => {
                self.sibling_entry(false);
            }
            C::UpHeading => {
                self.up_entry();
            }
            C::Start => {
                self.edge_with_mark(Move::Start);
            }
            C::End => {
                self.edge_with_mark(Move::End);
            }
            C::LineDown => {
                self.apply_move(Move::Lines(1));
            }
            C::LineUp => {
                self.apply_move(Move::Lines(-1));
            }
            C::PageDown => {
                self.apply_move(Move::Page);
            }
            C::HalfPageDown => {
                self.apply_move(Move::HalfPages(1));
            }
            C::HalfPageUp => {
                self.apply_move(Move::HalfPages(-1));
            }
            _ => return false,
        }
        if command != C::Recenter {
            if self.tree_only() {
                self.tree.recenter.reset();
            } else {
                self.recenter.reset();
            }
        }
        if self.tree_only() {
            super::window::synchronize_companion(self);
        }
        true
    }

    fn pop_source_mark(&mut self) -> bool {
        if self.buffer.marks.last().is_some_and(|mark| {
            self.link_landing
                .clone()
                .is_some_and(|landing| landing.line == mark.line)
                && mark.line == self.point
        }) {
            self.buffer.marks.pop();
            self.link_landing = None;
        }
        if let Some(mark) = self.buffer.marks.pop() {
            if self
                .link_landing
                .clone()
                .is_some_and(|landing| landing.line == mark.line)
            {
                self.link_landing = None;
            }
            self.restore_mark(mark);
            self.pulse_current_line();
            true
        } else {
            false
        }
    }

    fn refresh_picker(&mut self) {
        let Some(picker) = &mut self.picker else {
            return;
        };
        let query = picker.query.clone();
        let matches = self
            .symbol_candidates(&query, None)
            .expect("UI picker has no cancelled worker");
        let picker = self.picker.as_mut().unwrap();
        picker.matches = matches;
        picker.selected = picker.selected.min(picker.matches.len().saturating_sub(1));
        self.preview_picker();
    }

    fn preview_picker(&mut self) {
        let line = self
            .picker
            .as_ref()
            .and_then(|picker| picker.matches.get(picker.selected))
            .map(|index| self.buffer.outline[*index].line);
        if let Some(line) = line {
            self.go_to(line);
        }
    }

    fn row_styled(&self, line: usize) -> bool {
        let index = line - 1;
        let chunk = index / CHUNK;
        let offset = index % CHUNK;
        self.cache
            .get(&chunk)
            .is_some_and(|rows| rows.get(offset).is_some())
            && self.partial.get(&chunk).is_none_or(|ready| ready[offset])
    }

    fn chunk_styled(&self, chunk: usize) -> bool {
        self.cache.contains_key(&chunk) && !self.partial.contains_key(&chunk)
    }

    /// Whether `line` has its final rows, so no request needs to cover it.
    fn row_exact(&self, line: usize) -> bool {
        self.row_styled(line) && !self.approximate.contains(&((line - 1) / CHUNK))
    }

    fn request_visible(&mut self) {
        self.request_visible_with_demand(self.worker_setup.demand);
    }

    fn request_visible_with_demand(&mut self, demand: HighlightDemand) {
        // Geometry remains independent of the exact whole-file syntax proof.
        // Arm its ordinary admission before that proof can skip syntax demand.
        if self.projection_failed && !self.projection_covers_viewport() {
            self.source_dirty |= SOURCE_RESULTS_DIRTY;
            crate::event_trace::record_work(
                crate::event_trace::WorkKind::Armed,
                u64::from(SOURCE_RESULTS_DIRTY),
            );
        }
        let scope_changed = self.worker_setup.demand != demand;
        self.worker_setup.demand = demand;
        self.demand_scope_changed |= scope_changed;
        if !scope_changed
            && self.fully_cached
            && self.cache.len() == self.buffer.total.div_ceil(CHUNK)
            && self.partial.is_empty()
            && self.approximate.is_empty()
        {
            return;
        }
        if self.fully_cached {
            // A cache retirement invalidates the old complete-cache proof even
            // when the placed viewport itself has not changed.
            self.source_dirty |= SOURCE_DEMAND_DIRTY;
            crate::event_trace::record_work(
                crate::event_trace::WorkKind::Armed,
                u64::from(SOURCE_DEMAND_DIRTY),
            );
        }
        let layout = self.frame_layout();
        let key = DemandKey {
            top: self.top,
            first: layout.content_top(self.top),
            height: layout.rects.body.height,
            projection: self.projection_generation,
            outline: self.outline_generation,
            folds: self.fold_generation,
            theme: self.theme_generation,
            search: self.search_generation,
            selected: self.search().map(|search| search.occurrences.selected),
            matches: self
                .search()
                .map_or_default(|search| search.occurrences.occurrences.len()),
            picker_rows: self.picker_rows(),
            demand,
            tree: layout.tree,
        };
        if self.demand_key != Some(key) || scope_changed {
            self.demand_key = Some(key);
            self.source_dirty |= SOURCE_DEMAND_DIRTY;
            crate::event_trace::record_work(
                crate::event_trace::WorkKind::Armed,
                u64::from(SOURCE_DEMAND_DIRTY),
            );
        }
    }

    pub(super) fn submit_visible_demand(&mut self) {
        if self.source_dirty & SOURCE_DEMAND_DIRTY == 0 {
            return;
        }
        self.source_dirty &= !SOURCE_DEMAND_DIRTY;
        let scope_changed = std::mem::take(&mut self.demand_scope_changed);
        let demand = self.worker_setup.demand;
        if !self.highlighting || self.buffer.total == 0 {
            return;
        }
        // A completed exact whole-file cache covers every viewport, fold and
        // mark without asking the chunk maps again. Retirement and syntax-colour
        // changes clear fully_cached; partial or approximate installations cannot
        // use this proof. A changed demand still updates worker membership.
        if !scope_changed
            && self.fully_cached
            && self.cache.len() == self.buffer.total.div_ceil(CHUNK)
            && self.partial.is_empty()
            && self.approximate.is_empty()
        {
            return;
        }
        #[cfg(test)]
        {
            self.request_scans += 1;
        }
        let viewport_only = demand == HighlightDemand::Visible;
        let first = self.frame_layout().content_top(self.top);
        if self.visible.line_at(first).is_none() {
            return;
        }
        let mut needed: Vec<usize> = Vec::new();
        let mut visible = viewport_only.then(Vec::<Vec<usize>>::new);
        let end = (first + self.viewport()).min(self.visible.len);
        if let Some(offsets) = &mut visible {
            // Demand only visible, missing rows. Group them by chunk for one
            // result per request; folded-out rows are not emitted.
            for row in first..end {
                if let Some(line) = self.visible.line_at(row) {
                    if self.row_exact(line) {
                        continue;
                    }
                    let index = line - 1;
                    let chunk = index / CHUNK;
                    let slot = match needed.iter().position(|needed| *needed == chunk) {
                        Some(slot) => slot,
                        None => {
                            needed.push(chunk);
                            offsets.push(Vec::new());
                            needed.len() - 1
                        }
                    };
                    offsets[slot].push(index % CHUNK);
                }
            }
        } else {
            let prefetch = self.viewport().clamp(8, 32);
            let nearby = self.top.saturating_sub(prefetch)..self.top;
            let ahead = end..(end + prefetch).min(self.visible.len);
            for row in (first..end).chain(ahead).chain(nearby.rev()) {
                if let Some(line) = self.visible.line_at(row) {
                    let chunk = (line - 1) / CHUNK;
                    let exact = self.chunk_styled(chunk) && !self.approximate.contains(&chunk);
                    if !exact && !needed.contains(&chunk) {
                        needed.push(chunk);
                    }
                }
            }
            for chunk in self.visible_mark_chunks() {
                let exact = self.chunk_styled(chunk) && !self.approximate.contains(&chunk);
                if !exact && !needed.contains(&chunk) {
                    needed.push(chunk);
                }
            }
        }
        let pending_covers_rows = visible.as_ref().is_none_or(|offsets| {
            needed.iter().zip(offsets).all(|(chunk, wanted)| {
                self.pending_visible.get(chunk).is_some_and(|pending| {
                    wanted
                        .iter()
                        .all(|offset| pending.binary_search(offset).is_ok())
                })
            })
        });
        if !scope_changed
            && (needed.is_empty()
                || (pending_covers_rows && needed.iter().all(|chunk| self.pending.contains(chunk))))
        {
            return;
        }
        self.pending = needed.iter().copied().collect();
        self.pending_visible.clear();
        if let Some(offsets) = &visible {
            self.pending_visible
                .extend(needed.iter().copied().zip(offsets.iter().cloned()));
        }
        self.full_pending = self.worker_setup.full_eligible
            && demand == HighlightDemand::FullCache
            && !self.fully_cached;
        #[cfg(test)]
        self.requested.extend(&needed);
        if self
            .request
            .send(Request {
                epoch: self.highlight_epoch,
                chunks: needed,
                visible,
                full_pass: self.full_pending,
                syntax: self.worker_setup.syntax,
                context: crate::event_trace::current(),
                notification: crate::wake::NotificationContext::capture()
                    .for_worker(crate::wake::SOURCE_RESULTS),
            })
            .is_err()
        {
            self.source_dirty |= SOURCE_RESULTS_DIRTY;
            crate::event_trace::record_work(
                crate::event_trace::WorkKind::Armed,
                u64::from(SOURCE_RESULTS_DIRTY),
            );
        }
    }

    pub(super) fn first_viewport_ready(&self) -> bool {
        let layout = self.frame_layout();
        let first = layout.content_top(self.top);
        let end = (first + layout.rects.body.height).min(self.visible.len);
        let key = readiness::Key {
            top: self.top,
            height: layout.rects.body.height,
            first,
            end,
            geometry_ready: self.projection_covers_viewport(),
            tree_without_contents: self.tree_only() && layout.companion.is_none(),
        };
        self.viewport_readiness.get(key, || {
            key.geometry_ready
                && (key.tree_without_contents
                    || (first..end).all(|row| {
                        self.visible.line_at(row).is_none_or(|line| {
                            self.row_styled(line) && self.literal_style_ready(line)
                        })
                    }))
        })
    }

    #[cfg(test)]
    pub(super) fn first_viewport_has_syntax_color(&self) -> bool {
        let first = self.frame_layout().content_top(self.top);
        let end = (first + self.viewport()).min(self.visible.len);
        (first..end)
            .filter_map(|row| self.visible.line_at(row))
            .any(|line| {
                self.cache
                    .get(&((line - 1) / CHUNK))
                    .and_then(|rows| rows.get((line - 1) % CHUNK))
                    .is_some_and(|row| row.contains("\x1b["))
            })
    }

    /// Waits on a worker until the first viewport is highlighted, stopping at
    /// the job's deadline or when the job is cancelled.
    pub(super) fn wait_for_first_viewport(&mut self, permit: &WorkerPermit) -> Result<(), String> {
        let _stage = crate::event_trace::stage("first viewport wait");
        self.wait_in_worker(
            permit,
            "initial syntax rendering",
            Self::first_viewport_ready,
        )
    }

    /// Poll in a worker until `ready` holds, stopping at the job's deadline
    /// or when the job is cancelled.
    fn wait_in_worker(
        &mut self,
        permit: &WorkerPermit,
        what: &str,
        ready: impl Fn(&Self) -> bool,
    ) -> Result<(), String> {
        while !ready(self) {
            self.poll();
            if permit.cancelled() {
                return Err("cancelled".to_owned());
            }
            if permit.deadline().is_some_and(|due| Instant::now() >= due) {
                return Err(format!("{what} timed out"));
            }
            thread::sleep(Duration::from_millis(1));
        }
        Ok(())
    }

    /// Admit the shared terminal outline outcome in this window.
    fn adopt_outline(&mut self, outline: Result<Arc<PreparedOutline>, Arc<str>>) {
        match outline {
            Ok(outline) => self.install_outline((*outline).clone()),
            Err(error) => {
                self.outline_failure = Some(error);
                self.outline_ready = true;
                self.outline_generation += 1;
                self.jump_awaiting_outline = None;
            }
        }
    }

    /// The installed outline's shared arrays, when it is ready without failure.
    /// They belong to this view's resource and mode: neither changes after
    /// construction, and readiness comes only from this buffer's own service
    /// or, for an attached window, from a peer sharing this buffer.
    fn ready_prepared_outline(&self) -> Option<PreparedOutline> {
        (self.outline_ready && self.outline_failure.is_none()).then(|| PreparedOutline {
            symbols: self.buffer.outline.clone(),
            parents: self.buffer.outline_parents.clone(),
            at_line: self.buffer.outline_at_line.clone(),
        })
    }

    /// The symbols the background parse found, in place.
    fn install_outline(&mut self, outline: PreparedOutline) {
        // The resolved outline can give the window a header row it did not
        // have while the outline was pending.
        let before = self.window_rows();
        self.buffer.outline = outline.symbols;
        self.fold_markers = fold_marker_lines(&self.buffer.outline, &self.folded);
        self.tree_projection = super::outline_tree::TreeProjection::default();
        self.tree_levels.clear();
        self.tree_levels
            .extend(self.buffer.outline.iter().map(|symbol| symbol.depth));
        self.tree.range_end = self.tree_levels.len();
        self.outline_generation += 1;
        self.buffer.outline_parents = outline.parents;
        self.buffer.outline_at_line = outline.at_line;
        self.outline_ready = true;
        if let Some(pending) = self.zoom_pending.take() {
            // The bounded resolution found this very symbol of the outline.
            self.zoom = self.buffer.outline.iter().position(|symbol| {
                (
                    symbol.line,
                    symbol.end_line,
                    symbol.depth,
                    &symbol.qualified,
                ) == (
                    pending.line,
                    pending.end_line,
                    pending.depth,
                    &pending.qualified,
                )
            });
        }
        self.rebuild_visibility(self.visible_row().saturating_sub(self.top));
        if self.jump_awaiting_outline.take() == Some((self.point, self.top)) {
            self.place_jump();
        } else if !self.tree_only() {
            self.keep_point_through_layout(before);
        }
        self.refresh_picker();
        if self.tree_only() {
            self.select_current_symbol();
            self.refresh_tree_search();
        }
    }

    /// The next worker result already waiting.
    fn next_result(&mut self) -> Result<HighlightResult, mpsc::TryRecvError> {
        #[cfg(test)]
        if let Some(held) = self.held_results.pop_front() {
            return Ok(held);
        }
        match self.result.try_recv() {
            Err(mpsc::TryRecvError::Empty) if self.request.disconnected() => {
                Err(mpsc::TryRecvError::Disconnected)
            }
            result => result,
        }
    }

    /// Adopt the actor's complete snapshot of the ready rows of a chunk.
    fn store_chunk_rows(
        &mut self,
        chunk: usize,
        visible: Option<Vec<usize>>,
        rows: Arc<Vec<String>>,
        typed: Option<Arc<SyntaxChunk>>,
    ) {
        self.viewport_readiness.invalidate();
        // Rows offscreen are painted afresh when they scroll into view.
        let first = self.frame_layout().content_top(self.top);
        let end = (first + self.viewport()).min(self.visible.len);
        if (first..end).any(|row| {
            self.visible
                .line_at(row)
                .is_some_and(|line| (line - 1) / CHUNK == chunk)
        }) {
            self.paint_changed();
        }
        if let Some(offsets) = visible {
            let mut ready = [false; CHUNK];
            for offset in offsets {
                if let Some(row) = ready.get_mut(offset) {
                    *row = true;
                }
            }
            self.partial.insert(chunk, ready);
        } else {
            self.partial.remove(&chunk);
        }
        self.cache.insert(chunk, rows);
        if !self.literal_styled.is_empty() {
            let end = ((chunk + 1) * CHUNK).min(self.buffer.total);
            self.literal_styled[chunk * CHUNK..end].fill(false);
        }
        match typed {
            Some(typed) => self.typed_cache.insert(chunk, typed),
            None => self.typed_cache.remove(&chunk),
        };
    }

    pub(super) fn poll(&mut self) -> bool {
        let changed = self.poll_preparation();
        let changed = self.poll_search_work() || changed;
        if changed {
            // Adoption owns paint invalidation. Offscreen cache/search progress
            // still updates readiness, but cannot revoke an unchanged body.
            self.viewport_readiness.invalidate();
        }
        changed
    }

    // Style admission can collect geometry and syntax, but cannot install a
    // semantic search result after the frame's contents have been composed.
    fn poll_preparation(&mut self) -> bool {
        self.refresh_buffer_state();
        if self.preparation_work() == 0 {
            return false;
        }
        #[cfg(test)]
        {
            self.preparation_entries += 1;
        }
        let mut collect = (!self.outline_ready && self.outline_started)
            || self.source_dirty & SOURCE_RESULTS_DIRTY != 0
            || self.results_backlog
            || self.publication_seen != self.request.publication_generation();
        #[cfg(test)]
        {
            collect |= !self.held_results.is_empty();
        }
        self.source_dirty &= !SOURCE_RESULTS_DIRTY;
        let old_projection = self.projection_generation;
        let layout = self.frame_layout();
        if !layout.tree {
            self.project_rows(layout.rects.body.width);
        }
        self.submit_visible_demand();
        collect |= self.source_dirty & SOURCE_RESULTS_DIRTY != 0;
        self.source_dirty &= !SOURCE_RESULTS_DIRTY;
        // Capture before draining. A publication racing the drain keeps its
        // newer generation outstanding, including one already in the channel.
        let published = self.request.publication_generation();
        collect |= published != self.publication_seen;
        let service_backlog = collect && self.request.poll();
        let mut changed = old_projection != self.projection_generation;
        changed |= self.poll_literal_style();
        if let Some(result) = self.projection_job.as_ref().and_then(WorkerJob::poll) {
            crate::event_trace::record_work(
                crate::event_trace::WorkKind::Collected,
                crate::wake::SOURCE_RESULTS,
            );
            self.projection_job = None;
            self.projection_recovery_window = None;
            self.projection_recovery_opening = None;
            match result {
                Ok(prepared) => {
                    let applicable = prepared.window.as_ref().is_none_or(|window| {
                        window.folds == self.fold_generation
                            && window.outline == self.outline_generation
                            && window.theme == faces::generation()
                            && window.zoom == self.zoom_extent()
                    });
                    if applicable {
                        let prepared = prepared.into_inner();
                        self.adopt_projection_rows(
                            prepared.projection,
                            prepared.window.map(|window| window.rows),
                        );
                    } else {
                        drop(prepared);
                        self.source_dirty |= SOURCE_RESULTS_DIRTY;
                    }
                }
                Err(error) => {
                    // Keep truthful coverage and re-window on demand, without
                    // restarting the failed full request on every poll/draw.
                    self.projection_failed = true;
                    self.error = Some(error);
                }
            }
            changed = true;
        }
        if collect
            && !self.outline_ready
            && let Some(outline) = self.request.outline()
        {
            self.adopt_outline(outline);
            changed = true;
        }
        // Take a bounded number of worker results per poll, so no producer
        // can keep the UI thread from drawing; the rest wait for the next
        // turn of the event loop.
        self.results_backlog = service_backlog;
        for taken in 0.. {
            if !collect {
                break;
            }
            if taken == MAX_RESULTS_PER_POLL {
                self.results_backlog = true;
                break;
            }
            let result = match self.next_result() {
                Ok(result) => {
                    crate::event_trace::record_work(
                        crate::event_trace::WorkKind::Collected,
                        crate::wake::SOURCE_RESULTS,
                    );
                    result
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    changed |= std::mem::replace(&mut self.full_pending, false);
                    if !self.pending.is_empty() {
                        let first = self.frame_layout().content_top(self.top);
                        let end = (first + self.viewport()).min(self.visible.len);
                        let visible = (first..end).any(|row| {
                            self.visible
                                .line_at(row)
                                .is_some_and(|line| self.pending.contains(&((line - 1) / CHUNK)))
                        });
                        self.error =
                            Some("Syntax highlighting stopped; showing plain text".to_owned());
                        for chunk in self.pending.drain().collect::<Vec<_>>() {
                            let first = chunk * CHUNK + 1;
                            let last = (first + CHUNK).min(self.buffer.total + 1);
                            let rows = (first..last).map(|line| self.source_line(line)).collect();
                            self.cache.insert(chunk, Arc::new(rows));
                            self.partial.remove(&chunk);
                        }
                        if visible {
                            self.paint_changed();
                        }
                        changed = true;
                    }
                    // No exact rows can follow; plain or approximate rows stay.
                    self.approximate.clear();
                    break;
                }
            };
            match result {
                HighlightResult::FullComplete(result, syntax, epoch) => {
                    if epoch != self.highlight_epoch {
                        continue;
                    }
                    if !self.full_pending || syntax != self.worker_setup.syntax {
                        continue;
                    }
                    self.full_pending = false;
                    match result {
                        Ok(())
                            if self.cache.len() == self.buffer.total.div_ceil(CHUNK)
                                && self.partial.is_empty() =>
                        {
                            self.pending.clear();
                            self.pending_visible.clear();
                            self.fully_cached = true;
                        }
                        Ok(()) => {
                            self.error = Some("Full syntax cache is incomplete".to_owned());
                            changed = true;
                        }
                        Err(error) => {
                            self.error = Some(error);
                            changed = true;
                        }
                    }
                }
                // Burial releases rows, so ignore results queued before it.
                // Within one epoch immutable source rows remain reusable.
                HighlightResult::Chunk {
                    epoch,
                    chunk,
                    visible,
                    rows,
                    typed,
                    syntax,
                    approximate,
                } => {
                    if epoch != self.highlight_epoch {
                        continue;
                    }
                    if syntax != self.worker_setup.syntax {
                        // Highlighted in colours the view has left.
                        continue;
                    }
                    let requested = self.pending.contains(&chunk);
                    if approximate {
                        // Exact rows already here are never replaced; the
                        // request stays pending until exact rows arrive.
                        let exact =
                            self.cache.contains_key(&chunk) && !self.approximate.contains(&chunk);
                        let Ok(rows) = rows else {
                            continue;
                        };
                        if exact {
                            continue;
                        }
                        self.approximate.insert(chunk);
                        // Some rows only, when the worker parsed only
                        // through the rows a viewport asked for.
                        self.store_chunk_rows(chunk, visible, rows, typed);
                        changed = true;
                        continue;
                    }
                    let was_approximate = self.approximate.remove(&chunk);
                    if was_approximate
                        && self
                            .literal_style_line
                            .is_some_and(|line| (line - 1) / CHUNK == chunk)
                    {
                        // A long-line style started from the approximate row.
                        self.literal_style_job = None;
                        self.literal_style_line = None;
                    }
                    let mut visible = visible;
                    let rows = match rows {
                        Ok(rows) => rows,
                        Err(error) => {
                            self.error = Some(error);
                            visible = None;
                            let first = chunk * CHUNK + 1;
                            let last = (first + CHUNK).min(self.buffer.total + 1);
                            Arc::new((first..last).map(|line| self.source_line(line)).collect())
                        }
                    };
                    self.store_chunk_rows(chunk, visible, rows, typed);
                    // A result for an older viewport can share this chunk.
                    // Keep waiting until the current row demand is covered.
                    let covered = self.pending_visible.get(&chunk).is_none_or(|wanted| {
                        self.partial
                            .get(&chunk)
                            .is_none_or(|ready| wanted.iter().all(|offset| ready[*offset]))
                    });
                    if covered {
                        self.pending.remove(&chunk);
                        self.pending_visible.remove(&chunk);
                    }
                    let first = self.frame_layout().content_top(self.top);
                    let end = (first + self.viewport()).min(self.visible.len);
                    changed |= requested
                        || (first..end).any(|row| {
                            self.visible
                                .line_at(row)
                                .is_some_and(|line| (line - 1) / CHUNK == chunk)
                        });
                }
            }
        }
        if !self.fully_cached && !self.full_pending && self.cache.len() > 16 {
            let center = self
                .visible
                .line_at(self.top)
                .unwrap_or(1)
                .saturating_sub(1)
                / CHUNK;
            let mark_chunks = self.visible_mark_chunks();
            let first = self.frame_layout().content_top(self.top);
            let visible_chunks: HashSet<_> = (first
                ..(first + self.viewport()).min(self.visible.len))
                .filter_map(|row| self.visible.line_at(row))
                .map(|line| (line - 1) / CHUNK)
                .collect();
            let cached_chunks = self.cache.len();
            self.cache.retain(|chunk, _| {
                chunk.abs_diff(center) < 8
                    || visible_chunks.contains(chunk)
                    || mark_chunks.contains(chunk)
            });
            self.typed_cache
                .retain(|chunk, _| self.cache.contains_key(chunk));
            self.partial
                .retain(|chunk, _| self.cache.contains_key(chunk));
            self.approximate
                .retain(|chunk| self.cache.contains_key(chunk));
            if self.cache.len() != cached_chunks {
                self.retire_uncached_styles();
                self.viewport_readiness.invalidate();
                self.source_dirty |= SOURCE_DEMAND_DIRTY;
                crate::event_trace::record_work(
                    crate::event_trace::WorkKind::Armed,
                    u64::from(SOURCE_DEMAND_DIRTY),
                );
            }
        }
        // Cached readiness proves an idle large-line scan has no work. A live
        // job must still be polled/cancelled even when the viewport moved.
        if self.literal_style_job.is_some()
            || (!self.literal_lines.is_empty() && self.highlighting && !self.first_viewport_ready())
        {
            self.prepare_visible_large_styles();
        }
        if changed {
            // Adoption owns paint invalidation. Offscreen cache/search progress
            // still updates readiness, but cannot revoke an unchanged body.
            self.viewport_readiness.invalidate();
        }
        if !self.results_backlog {
            self.publication_seen = published;
        }
        changed
    }

    /// Rows painted before now may differ from rows painted after: no
    /// frame keeps body rows across this change.
    fn paint_changed(&mut self) {
        self.paint_revision = self.paint_revision.wrapping_add(1);
        self.viewport_readiness.invalidate();
        self.source_dirty |= SOURCE_DEMAND_DIRTY;
        crate::event_trace::record_work(
            crate::event_trace::WorkKind::Armed,
            u64::from(SOURCE_DEMAND_DIRTY),
        );
    }

    /// Local optional work plus a shared publication-generation load.
    /// Pending jobs retain their existing bounded adoption deadlines.
    fn preparation_work(&self) -> u32 {
        let mut dirty = self.source_dirty;
        let (committed, consumed) = self.source_result_readiness();
        if committed != consumed
            || (!self.outline_ready && self.outline_started)
            || self.results_backlog
            || self.projection_job.is_some()
            || self.literal_style_job.is_some()
        {
            dirty |= SOURCE_RESULTS_DIRTY;
        }
        #[cfg(test)]
        if !self.held_results.is_empty() {
            dirty |= SOURCE_RESULTS_DIRTY;
        }
        dirty
    }

    pub(super) fn optional_work(&self) -> u32 {
        self.preparation_work()
            | if self.search_work_pending() {
                SOURCE_RESULTS_DIRTY
            } else {
                0
            }
    }

    /// A subscriber's committed/consumed pair, independent of which peer last
    /// drained the shared service. This accessor is non-consuming and lock-free.
    pub(in crate::tui) fn source_result_readiness(&self) -> (u64, u64) {
        (self.request.publication_generation(), self.publication_seen)
    }

    pub(super) fn waiting(&self) -> bool {
        self.waiting_with_provisional(false)
    }

    /// A preview can retain covered window rows while exact refinement waits.
    pub(super) fn waiting_with_provisional(&self, accept_provisional: bool) -> bool {
        let publication_pending = accept_provisional && {
            let (committed, consumed) = self.source_result_readiness();
            committed != consumed
        };
        publication_pending
            || self.search_work_pending()
            || self.projection_job.is_some()
            || self.literal_style_job.is_some()
            || self.pending.iter().any(|chunk| {
                if !accept_provisional || !self.approximate.contains(chunk) {
                    return true;
                }
                self.pending_visible.get(chunk).map_or_else(
                    || !self.chunk_styled(*chunk),
                    |wanted| {
                        wanted
                            .iter()
                            .any(|offset| !self.row_styled(chunk * CHUNK + offset + 1))
                    },
                )
            })
            || self.results_backlog
            || self.full_pending
    }

    pub(super) fn picker_wheel(
        &mut self,
        mouse: MouseEvent,
        layout: FrameLayout,
        target: MouseTarget,
    ) {
        // External candidate data and native candidate data are separate.
        if !self.tree_only() && (self.search().is_some() || self.picker.is_some()) {
            self.scroll_content_from_mouse(mouse, layout.mouse_body(target));
        } else {
            // Ordinary and tree wheels retain their unbounded baseline.
            self.handle_in(Event::Mouse(mouse), None);
        }
    }

    /// Return true when the viewer should close. Mouse events have already
    /// been routed to window-local or frame-panel coordinates by the loop.
    #[cfg(test)]
    pub(super) fn handle(&mut self, input: Event) -> bool {
        let layout = self.frame_layout();
        let presented = match &input {
            Event::Mouse(mouse) => layout
                .route_mouse(*mouse)
                .map(|routed| (layout, routed.target)),
            _ => None,
        };
        self.handle_in(input, presented)
    }

    pub(super) fn handle_in(
        &mut self,
        input: Event,
        presented_mouse: Option<(FrameLayout, MouseTarget)>,
    ) -> bool {
        self.handle_in_with_point_input(
            input,
            presented_mouse,
            super::cell_map::PointInput::direct_adapter(),
        )
    }

    pub(super) fn handle_in_with_position(
        &mut self,
        input: Event,
        presented_mouse: Option<(FrameLayout, MouseTarget)>,
        hit: Option<super::motion::VisualPoint>,
    ) -> bool {
        self.handle_in_with_point_input(
            input,
            presented_mouse,
            super::cell_map::PointInput::Presented(hit),
        )
    }

    fn handle_in_with_point_input(
        &mut self,
        input: Event,
        presented_mouse: Option<(FrameLayout, MouseTarget)>,
        point_input: super::cell_map::PointInput,
    ) -> bool {
        self.refresh_buffer_state();
        let was_tree = self.tree_only();
        if let Event::Key(key) = input
            && self.search().is_none()
            && self.picker.is_none()
            && super::window::companion_key(self, key)
        {
            self.request_visible();
            return false;
        }
        let close = self.handle_input(input, presented_mouse, point_input);
        super::window::synchronize_companion(self);
        // The tree does not request syntax, so the contents may have missed
        // chunks (after a resize or a jump) while it was open.
        if was_tree && !self.tree_only() {
            self.source_dirty |= SOURCE_DEMAND_DIRTY;
            crate::event_trace::record_work(
                crate::event_trace::WorkKind::Armed,
                u64::from(SOURCE_DEMAND_DIRTY),
            );
            self.request_visible();
        }
        close
    }

    fn handle_input(
        &mut self,
        input: Event,
        presented_mouse: Option<(FrameLayout, MouseTarget)>,
        point_input: super::cell_map::PointInput,
    ) -> bool {
        // Before any presentation, only the ordinary unbounded wheel has
        // enough information to act. Native and hit-tested actions need the
        // actual presented allocation; None never synthesizes current geometry.
        if let Event::Mouse(mouse) = input {
            if presented_mouse.is_none()
                && (wheel_direction(mouse.kind).is_none()
                    || !self.tree_only() && (self.search().is_some() || self.picker.is_some()))
            {
                return false;
            }
            if presented_mouse.is_none() && !self.tree_only() {
                self.clear_hover();
            }
        }
        if let Event::Mouse(mouse) = input
            && let Some((layout, target)) = presented_mouse
        {
            if self.tree_only()
                && layout.panel_input(target)
                && wheel_direction(mouse.kind).is_none()
            {
                return false;
            }
            if !self.tree_only()
                && (layout.panel_input(target)
                    || target == MouseTarget::Frame(layout.frame)
                        && (self.search().is_some() || self.picker.is_some()))
            {
                if self.search().is_none() && self.picker.is_none() {
                    if let Some(direction) = wheel_direction(mouse.kind) {
                        self.clear_hover();
                        self.scroll(direction);
                    }
                    return false;
                }
                let candidate = layout.candidate_input(mouse, target);
                if !candidate || wheel_direction(mouse.kind).is_some() {
                    self.clear_hover();
                }
                // Search links were painted in frame candidate coordinates.
                // Prompt/echo misses must never inspect window-body links.
                if self.search().is_some() && candidate {
                    if matches!(
                        mouse.kind,
                        MouseEventKind::Moved | MouseEventKind::Down(MouseButton::Left)
                    ) {
                        self.update_hover(mouse);
                    } else if wheel_direction(mouse.kind).is_some() {
                        self.clear_hover();
                    }
                    if mouse.kind == MouseEventKind::Down(MouseButton::Left)
                        && let Some(hit) = self.link_hit_at(mouse)
                    {
                        self.pending_link = Some((
                            hit.target.clone(),
                            mouse.modifiers.contains(KeyModifiers::ALT),
                        ));
                        return false;
                    }
                }
                self.handle_picker_mouse(mouse, layout, target);
                return false;
            }
        }
        if let Event::Mouse(mouse) = &input
            && let Some((layout, target)) = presented_mouse.filter(|_| !self.tree_only())
        {
            if self.header_mouse(*mouse, layout.header_input(target)) {
                return false;
            }
            let link_mouse = link_pointer(*mouse, layout, target);
            if matches!(
                mouse.kind,
                MouseEventKind::Moved | MouseEventKind::Down(MouseButton::Left)
            ) {
                if let Some(link_mouse) = link_mouse {
                    self.update_hover(link_mouse);
                } else {
                    self.clear_hover();
                }
            } else if matches!(
                mouse.kind,
                MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
            ) {
                self.clear_hover();
            }
            if mouse.kind == MouseEventKind::Down(MouseButton::Left)
                && let Some(hit) = link_mouse.and_then(|mouse| self.link_hit_at(mouse))
            {
                self.pending_link = Some((
                    hit.target.clone(),
                    mouse.modifiers.contains(KeyModifiers::ALT),
                ));
                return false;
            }
        }
        if self.tree_only() {
            if self.tree_search().is_some() {
                match input {
                    Event::Key(key) if key.kind != KeyEventKind::Release => {
                        let action = super::search_ui::interpret_search_key(
                            key,
                            half_page(self.tree_rows()) as isize,
                            super::search_ui::SearchTabAction::Ignore,
                        );
                        self.apply_tree_search_action(action, None, Some(key));
                    }
                    Event::Mouse(mouse) => {
                        if let Some(direction) = wheel_direction(mouse.kind) {
                            self.step_tree_search(direction, false);
                        }
                    }
                    Event::Resize(width, height) => self.resize(width as usize, height as usize),
                    _ => {}
                }
                return false;
            }
            match input {
                Event::Key(key) if key.kind != KeyEventKind::Release => {
                    if key.modifiers == KeyModifiers::CONTROL && key.code == KeyCode::Char('l') {
                        self.named_input_command(super::keymap::Command::Recenter);
                        return false;
                    }
                    self.tree.recenter.reset();
                    if key.modifiers == KeyModifiers::CONTROL
                        && matches!(key.code, KeyCode::Char('s') | KeyCode::Char('r'))
                        || key.modifiers.is_empty() && key.code == KeyCode::Char('/')
                    {
                        self.named_input_command(if key.code == KeyCode::Char('r') {
                            super::keymap::Command::IsearchReverse
                        } else {
                            super::keymap::Command::IsearchForward
                        });
                        return false;
                    }
                    if key.modifiers.contains(KeyModifiers::CONTROL)
                        && key.code == KeyCode::Char('g')
                    {
                        self.named_input_command(super::keymap::Command::CancelTree);
                        return false;
                    }
                    // Shift only makes another character, so S-<down> is not <down>.
                    if !(key.modifiers.is_empty()
                        || key.modifiers == KeyModifiers::SHIFT
                            && matches!(key.code, KeyCode::Char(_) | KeyCode::BackTab))
                    {
                        return false;
                    }
                    if key.code == KeyCode::Esc {
                        self.named_input_command(super::keymap::Command::CancelTree);
                        return false;
                    }
                    if key.code == KeyCode::Char('t') {
                        self.named_input_command(super::keymap::Command::AcceptTree);
                        return false;
                    }
                    match key.code {
                        KeyCode::Enter => {
                            self.named_input_command(super::keymap::Command::AcceptTree);
                        }
                        KeyCode::Tab => {
                            if let Some(node) = self.tree_projection.node(self.tree.cursor) {
                                self.set_fold(node, None);
                            }
                        }
                        KeyCode::Right => {
                            if let Some(node) = self.tree_projection.node(self.tree.cursor) {
                                self.set_fold(node, Some(false));
                            }
                        }
                        KeyCode::BackTab | KeyCode::Left => {
                            if let Some(node) = self.tree_projection.node(self.tree.cursor) {
                                self.set_fold(node, Some(true));
                            }
                        }
                        KeyCode::Char('j') => self.symbol_tree().move_point(-1),
                        KeyCode::Char('k') => self.symbol_tree().move_point(1),
                        KeyCode::Char('l') | KeyCode::Char('n') => {
                            self.symbol_tree().sibling_entry(true)
                        }
                        KeyCode::Char('h') | KeyCode::Char('p') => {
                            self.symbol_tree().sibling_entry(false)
                        }
                        KeyCode::Char('u') => self.symbol_tree().up_entry(),
                        KeyCode::Char('g') => self.symbol_tree().point_to_start(),
                        KeyCode::Char('G') => self.symbol_tree().point_to_end(),
                        code => {
                            if let Some(motion) = scroll_key_move(code) {
                                self.symbol_tree().apply_move(motion);
                            }
                        }
                    }
                }
                Event::Mouse(mouse) => match mouse.kind {
                    MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => self
                        .symbol_tree()
                        .scroll(wheel_direction(mouse.kind).unwrap()),
                    MouseEventKind::Down(MouseButton::Left)
                        if presented_mouse
                            .and_then(|(layout, target)| layout.body_input(target))
                            .is_some_and(|body| {
                                body.contains(mouse.column as usize, mouse.row as usize)
                            }) =>
                    {
                        let body = presented_mouse
                            .and_then(|(layout, target)| layout.body_input(target))
                            .unwrap();
                        if self.tree.click(
                            (mouse.column as usize, mouse.row as usize),
                            TreeViewport {
                                body_start: body.origin.1,
                                height: body.visible.y + body.visible.height - body.origin.1,
                                width: body.visible.x + body.visible.width - body.origin.0,
                            },
                            self.tree_levels.len(),
                            Instant::now(),
                            false,
                        ) {
                            self.accept_tree();
                        }
                    }
                    _ => {}
                },
                Event::Resize(width, height) => self.resize(width as usize, height as usize),
                _ => {}
            }
            return false;
        }
        if self.search().is_some() {
            match input {
                Event::Key(key) if key.kind != KeyEventKind::Release => {
                    let action = super::search_ui::interpret_search_key(
                        key,
                        half_page(self.picker_rows()) as isize,
                        super::search_ui::SearchTabAction::Complete,
                    );
                    self.apply_line_search_action(action, None, Some(key), None);
                }
                Event::Mouse(mouse) => {
                    if let Some((layout, target)) = presented_mouse {
                        self.handle_picker_mouse(mouse, layout, target);
                    }
                }
                Event::Resize(width, height) => self.resize(width as usize, height as usize),
                _ => {}
            }
            return false;
        }
        if self.picker.is_some() {
            if let Event::Key(key) = input {
                if key.kind == KeyEventKind::Release {
                    return false;
                }
                let tab_action = super::search_ui::SearchTabAction::Step;
                let action = super::search_ui::interpret_search_key(
                    key,
                    half_page(self.picker_rows()) as isize,
                    tab_action,
                );
                if key.modifiers.contains(KeyModifiers::ALT) && key.code == KeyCode::Char('t') {
                    self.apply_symbol_picker_action(
                        super::search_ui::SearchKeyAction::EditCommand(
                            super::keymap::Command::InputKillAll,
                        ),
                        Some(super::keymap::Command::InputKillAll),
                        None,
                    );
                } else {
                    self.apply_symbol_picker_action(action, None, Some(key));
                }
            } else if let Event::Mouse(mouse) = input {
                if let Some((layout, target)) = presented_mouse {
                    self.handle_picker_mouse(mouse, layout, target);
                }
            } else if let Event::Resize(width, height) = input {
                self.resize(width as usize, height as usize);
            }
            return false;
        }
        match input {
            Event::Key(key) if key.kind != KeyEventKind::Release => {
                if key.modifiers == KeyModifiers::CONTROL && key.code == KeyCode::Char('l') {
                    self.recenter();
                    return false;
                }
                // Any other key restarts the `C-l` cycle, as in documents.
                self.recenter.reset();
                if key.modifiers == KeyModifiers::CONTROL
                    && matches!(key.code, KeyCode::Char('s') | KeyCode::Char('r'))
                    || key.modifiers.is_empty() && key.code == KeyCode::Char('/')
                {
                    self.named_input_command(if key.code == KeyCode::Char('r') {
                        super::keymap::Command::IsearchReverse
                    } else {
                        super::keymap::Command::IsearchForward
                    });
                    return false;
                }
                if key.modifiers.contains(KeyModifiers::ALT) && key.code == KeyCode::Char('t') {
                    self.named_input_command(super::keymap::Command::SearchHeadings);
                    return false;
                }
                if key.modifiers.is_empty() && key.code == KeyCode::Char('t') {
                    self.named_input_command(super::keymap::Command::ToggleTree);
                    return false;
                }
                if key.modifiers.is_empty() && key.code == KeyCode::Char('b') {
                    return !self.named_input_command(super::keymap::Command::PopMark);
                }
                if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('g') {
                    return false;
                }
                if key.modifiers == KeyModifiers::ALT
                    && matches!(key.code, KeyCode::Left | KeyCode::Right)
                {
                    self.named_input_command(if key.code == KeyCode::Right {
                        super::keymap::Command::FoldChildren
                    } else {
                        super::keymap::Command::UnfoldChildren
                    });
                    return false;
                }
                // Shift only makes another character, so S-<down> is not <down>.
                if !(key.modifiers.is_empty()
                    || key.modifiers == KeyModifiers::SHIFT
                        && matches!(key.code, KeyCode::Char(_) | KeyCode::BackTab))
                {
                    return false;
                }
                if matches!(key.code, KeyCode::Char('q') | KeyCode::Char('b')) {
                    return true;
                }
                if key.code == KeyCode::Esc {
                    return false;
                }
                match key.code {
                    KeyCode::Left => {
                        self.named_input_command(super::keymap::Command::FoldEntry);
                    }
                    KeyCode::Right => {
                        self.named_input_command(super::keymap::Command::UnfoldEntry);
                    }
                    KeyCode::Char('j') => self.move_point(-1),
                    KeyCode::Char('k') => self.move_point(1),
                    KeyCode::Char('g') => {
                        self.named_input_command(super::keymap::Command::Start);
                    }
                    KeyCode::Char('G') => {
                        self.named_input_command(super::keymap::Command::End);
                    }
                    KeyCode::Char('l') | KeyCode::Char('n') => {
                        self.named_input_command(super::keymap::Command::NextSibling);
                    }
                    KeyCode::Char('h') | KeyCode::Char('p') => {
                        self.named_input_command(super::keymap::Command::PreviousSibling);
                    }
                    KeyCode::Char('u') => {
                        self.named_input_command(super::keymap::Command::UpHeading);
                    }
                    code => {
                        if let Some(motion) = scroll_key_move(code) {
                            self.apply_move(motion);
                        }
                    }
                }
            }
            Event::Mouse(mouse) => match mouse.kind {
                MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                    self.scroll(wheel_direction(mouse.kind).unwrap())
                }
                MouseEventKind::Down(MouseButton::Left)
                    if presented_mouse
                        .and_then(|(layout, target)| layout.body_input(target))
                        .is_some_and(|body| {
                            body.contains(mouse.column as usize, mouse.row as usize)
                        }) =>
                {
                    let body = presented_mouse
                        .and_then(|(layout, target)| layout.body_input(target))
                        .unwrap();
                    let (_column, offset) = body
                        .content_offset(mouse.column as usize, mouse.row as usize)
                        .unwrap();
                    // A click on a blank row below the end of the file has no line.
                    let Some(line) = self.visible.line_at(self.top + offset) else {
                        return false;
                    };
                    let hit = point_input
                        .validated_hit(|buffer| {
                            self.position_witness(buffer, presented_mouse.unwrap().0)
                        })
                        .filter(|hit| self.cell_position_valid(line, *hit));
                    if hit.is_none() && !point_input.fixture() {
                        return false;
                    }
                    if line <= self.buffer.total && line != self.point {
                        self.push_mark(self.current_mark());
                        self.point = line;
                    }
                    if line <= self.buffer.total {
                        if let Some(hit) = hit {
                            self.accept_cell_position(hit);
                            self.point_part = Some((line, self.visible.part_at(self.top + offset)));
                            return false;
                        }
                        #[cfg(test)]
                        {
                            // Columns hidden by comment links are skipped, so the
                            // column is the source character under the click.
                            self.comment_link_line(line);
                            let hidden = self
                                .comment_links
                                .get(&line)
                                .map_or(&[][..], |links| &links.hidden);
                            let column = char_column_at(
                                &self.source_line_text(line),
                                hidden,
                                _column
                                    + self.literal_lines.get(line - 1).map_or_default(|literal| {
                                        literal.rows[self.visible.part_at(self.top + offset)]
                                            .columns
                                            .start
                                    }),
                            );
                            self.set_source_column(line, column);
                            self.point_part = Some((line, self.visible.part_at(self.top + offset)));
                        }
                    }
                }
                _ => {}
            },
            Event::Resize(width, height) => self.resize(width as usize, height as usize),
            _ => {}
        }
        false
    }

    pub(super) fn resize(&mut self, width: usize, height: usize) {
        let layout = self.layout_for_size(super::ScreenSize { width, height });
        self.width = width;
        self.fit_body(layout.rects.body, height);
    }

    /// Syntax remains unwrapped in the buffer; the body width selects its
    /// row projection. Frame height is menu-capacity metadata.
    fn fit_body(&mut self, body: canvas::Rect, frame_height: usize) {
        // Rows are highlighted without wrapping, so they do not depend on the
        // width: the cache and the full pass survive every resize.
        self.height = frame_height;
        if !self.tree_only() {
            self.project_rows(body.width);
        }
        self.top = self
            .top
            .min(super::eof_max_top(0, self.visible.len, body.height));
        if self.tree_only() {
            self.symbol_tree().keep_point_visible();
        } else {
            // A shorter window keeps its top line, which can leave point
            // below the body; scroll just far enough to show it, as a
            // document window's geometry fit does.
            self.keep_point_visible();
            self.request_visible();
        }
    }

    /// The line a link into this file lands on, resolved from the text and
    /// outline already loaded. `None` while a structural target waits for
    /// the outline.
    pub(super) fn link_line(&self, link: &FileLink) -> Option<io::Result<usize>> {
        if let Some(line) = link.line {
            return Some(line_in_file(line, self.buffer.total));
        }
        let search = link.search.as_deref().unwrap_or("1");
        if source_outline::is_structural_target(search)
            && self.buffer.major_mode.symbols().is_some()
        {
            if !self.outline_ready {
                return None;
            }
            return Some(
                source_outline::resolve_target(self.buffer.outline.as_ref(), search)
                    .map_err(io::Error::other)
                    .and_then(|line| {
                        line.ok_or_else(|| {
                            io::Error::new(io::ErrorKind::NotFound, format!("{search} not found"))
                        })
                    }),
            );
        }
        Some(search_line_in_bytes(&self.buffer.source, search))
    }

    /// Land on `line` as a followed link does in a freshly opened view,
    /// with point on the 1-based character `column` when given.
    pub(super) fn land_on_link(
        &mut self,
        line: usize,
        search: Option<&str>,
        column: Option<usize>,
    ) {
        self.aim_at_link(line, search, column);
        self.record_link_landing();
    }

    /// Move to a link's target without recording the landing, which waits
    /// until the view is shown.
    pub(super) fn aim_at_link(&mut self, line: usize, search: Option<&str>, column: Option<usize>) {
        self.landing_target = search.map(str::to_owned);
        self.landing_column = column;
        self.go_to(line);
        if let Some(column) = column {
            self.set_source_column(self.point, column);
        }
    }

    /// Point to `line`, shown, with the window placed as a jump places it.
    pub(super) fn go_to(&mut self, line: usize) {
        self.show_line(line);
        self.place_source_jump();
    }

    /// [`OutlineMotion::place_jump`], placed again once the outline
    /// arrives if it has not yet.
    fn place_source_jump(&mut self) {
        self.place_jump();
        self.jump_awaiting_outline = (!self.outline_ready).then_some((self.point, self.top));
    }

    /// Point to `line`, unfolding and widening as far as it needs.
    fn show_line(&mut self, line: usize) {
        self.cursor_visibility.explicit_motion();
        self.visual_point = None;
        self.point = line.clamp(1, self.buffer.total.max(1));
        self.point_column = None;
        self.point_position = None;
        self.point_part = None;
        self.reveal_line(self.point);
    }

    #[cfg(test)]
    pub(super) fn draw(&mut self, canvas: &mut Canvas) -> io::Result<()> {
        if self.tree.shown && !(self.external_picker_rows.is_some() && self.picker_contents_only) {
            self.refresh_companion_projection();
        }
        self.draw_at(canvas, Instant::now())
    }

    /// `draw` at an explicit time, so the landing pulse and header can be
    /// composed for a chosen instant instead of the wall clock.
    #[cfg(test)]
    fn draw_at(&mut self, canvas: &mut Canvas, now: Instant) -> io::Result<()> {
        self.draw_in(canvas, self.frame_layout(), now)
    }

    pub(super) fn draw_in(
        &mut self,
        canvas: &mut Canvas,
        layout: super::window::FrameLayout,
        now: Instant,
    ) -> io::Result<()> {
        // Motion since the last poll may have left a partial projection.
        self.cover_viewport_projection();
        if !layout.tree {
            self.project_rows(layout.rects.body.width);
            self.reveal_horizontal_point(layout.rects.body.width);
        }
        super::window::draw_windows(self, canvas, layout, now)
    }

    fn draw_leaf(
        &mut self,
        canvas: &mut Canvas,
        layout: super::window::FrameLayout,
        now: Instant,
    ) -> io::Result<()> {
        // Hit boxes belong to the cells that produced them. Keep those of
        // retained body rows; the companion tree never owns these hits.
        let body_start = layout.rects.body.y - layout.rects.total.y;
        if !layout.tree {
            let body = canvas.region(layout.rects.body);
            self.visible_links.retain(|hit| {
                hit.row
                    .checked_sub(body_start)
                    .is_some_and(|row| row < layout.rects.body.height && !body.paints(row))
            });
        }
        let point_row = self.visible_row();
        let current_line = self.current_line_frame_in(layout.active);
        let width = layout.rects.body.width;
        if !layout.tree {
            self.with_header(|header, view| header.draw(view, canvas, layout.rects.header, now));
        }
        let content_width = width.saturating_sub(1);
        if layout.tree {
            let rows = layout.rects.body.height;
            if self.buffer.outline.is_empty() && rows > 0 && self.external_picker_rows.is_none() {
                let status = if self.outline_ready {
                    "No symbols found"
                } else {
                    "Parsing outline…"
                };
                canvas.region(layout.rects.body).text(0, 0, status, width);
            }
            self.tree_lines.configure(
                self.tree_levels.len() * 2,
                self.outline_generation,
                width,
                faces::generation(),
                None,
            );
            let outline = &self.buffer.outline;
            let projection = &self.tree_projection;
            self.tree_lines.prepare(
                self.tree.top * 2..(self.tree.top + rows).min(self.tree_levels.len()) * 2,
                |index, text| {
                    let symbol = &outline[projection.node(index / 2).unwrap()];
                    if symbol.preamble {
                        super::outline_tree::write_preamble(&symbol.label, text);
                    } else {
                        write_source_tree_row(
                            text,
                            &outline[projection.node(index / 2).unwrap()],
                            index % 2 == 1,
                            true,
                        );
                    }
                },
            );
            self.tree.range_end = self.tree_levels.len();
            let tree_search = self
                .tree_search()
                .filter(|_| self.external_picker_rows.is_none());
            self.tree.draw(
                &SourceTreeEntries {
                    symbols: self.buffer.outline.as_ref(),
                    projection: &self.tree_projection,
                    lines: &self.tree_lines,
                    labels: &self.tree_labels,
                    ready: self.tree.search_ready(),
                    folded: &self.folded,
                },
                &mut canvas.region(layout.rects.body),
                TreeViewport {
                    body_start: 0,
                    height: rows,
                    width: content_width,
                },
                tree_search,
                self.tree_visible,
                layout.active,
            );
            if let Some(search) = tree_search {
                debug_assert_eq!(layout.panel.modeline.y, layout.rects.modeline.y);
                let prompt = format!(
                    "{SEARCH_PROMPT_STYLE}{} Tree search {}: \x1b[0m",
                    selection_counter(
                        search.selected,
                        search.matches.len(),
                        self.tree_levels.len()
                    ),
                    if search.direction < 0 { "←" } else { "→" },
                );
                crate::tui::search_ui::draw_minibuffer_query(
                    canvas,
                    layout.panel.prompt,
                    &prompt,
                    &search.query,
                    search.input_cursor,
                );
            }
            self.draw_footer(canvas, &layout);
            return Ok(());
        }
        let position_witness = canvas
            .positions
            .buffer
            .map(|buffer| self.position_witness(buffer, layout));
        let search_snapshot =
            canvas
                .source_search
                .as_ref()
                .map(|_| super::cell_map::Snapshot::Literal {
                    display: Arc::clone(&self.buffer.source),
                    raw: Arc::clone(&self.buffer.resource),
                });
        // One matcher per frame, not one per row.
        let search_matcher = self
            .mode
            .search()
            .filter(|_| self.external_picker_rows.is_none())
            .map(|search| Orderless::new(&search.query));
        let content_top = layout.content_top(self.top);
        if self.truncated() {
            self.size_horizontal_rows(layout.rects.body.height);
        }
        {
            let mut body = canvas.region(layout.rects.body);
            let canvas = &mut body;
            let body_start = layout.rects.body.y - layout.rects.total.y;
            for row in 0..layout.rects.body.height {
                // Styling publications invalidate the body paint before this
                // plan. Kept cells and their hit boxes need no row preparation.
                if !canvas.paints(row) {
                    continue;
                }
                let Some(line_number) = self.visible.line_at(content_top + row) else {
                    break;
                };
                self.prepare_literal_line(line_number);
                let part = self.visible.part_at(content_top + row);
                let screen_row = row;
                let local_row = body_start + row;
                let index = line_number - 1;
                let linked = self.comment_link_line(line_number).is_some();
                let truncated = self.truncated();
                let folded = self.fold_markers.contains(&line_number);
                let text_width = if truncated {
                    self.horizontal_text_width(width, line_number)
                } else {
                    content_width
                };
                if truncated {
                    self.prepare_horizontal_row(content_top + row, line_number, text_width);
                }
                let links = linked.then(|| &self.comment_links[&line_number]);
                let search = self
                    .mode
                    .search()
                    .filter(|_| self.external_picker_rows.is_none());
                let visible_literal = if truncated {
                    line_layout::horizontal_row(
                        &self.horizontal_rows,
                        content_top + row,
                        line_number,
                    )
                } else {
                    self.literal_lines
                        .get(index)
                        .map(|line| line.row(part).expect("visible literal row is present"))
                };
                if let Some(links) = links {
                    if let Some(literal) = visible_literal.as_ref() {
                        let columns = &literal.columns;
                        let origin = literal.indent + usize::from(truncated);
                        self.visible_links
                            .extend(links.hits(local_row, 0).filter_map(|mut hit| {
                                let start = hit.start.max(columns.start);
                                let end = hit.end.min(columns.end);
                                if start >= end {
                                    return None;
                                }
                                hit.start = start - columns.start + origin;
                                hit.end = end - columns.start + origin;
                                Some(hit)
                            }));
                    } else {
                        self.visible_links.extend(links.hits(local_row, 0));
                    }
                }
                let chunk = index / CHUNK;
                let offset = index % CHUNK;
                let line = self
                    .cache
                    .get(&chunk)
                    .and_then(|rows| rows.get(offset))
                    .filter(|_| self.partial.get(&chunk).is_none_or(|ready| ready[offset]));
                let syntax = self
                    .typed_cache
                    .get(&chunk)
                    .and_then(|rows| rows.row(offset));
                let row_width = if truncated {
                    text_width
                } else if folded {
                    width.saturating_sub(3)
                } else {
                    content_width
                };
                let matched = search.filter(|search| {
                    !search.query.is_empty() && search.matches.binary_search(&line_number).is_ok()
                });
                let pulse = self
                    .link_flash
                    .as_ref()
                    .filter(|pulse| pulse.line == line_number && pulse.active(now));
                // Only a row with matches or the pulse needs its character map.
                let write = if position_witness.is_some()
                    || search_snapshot.is_some()
                    || matched.is_some()
                    || pulse.is_some()
                {
                    canvas::CanvasRegion::text_mapped
                } else {
                    canvas::CanvasRegion::text
                };
                // Linked rows show their links, labels only, over bat's colours; plain
                // rows use the prepared syntax faces, else bat's colours, else
                // the plain source while highlighting is pending.
                let literal = visible_literal.as_ref();
                let end = if let Some(literal) = literal {
                    write(
                        canvas,
                        screen_row,
                        literal.indent + usize::from(truncated),
                        &literal.text,
                        if truncated {
                            text_width.saturating_sub(literal.indent)
                        } else {
                            self.projection_width
                                .saturating_sub(literal.indent + usize::from(literal.continued))
                        },
                    )
                } else {
                    let mut visible = std::mem::take(&mut self.link_text);
                    let end = match (links, syntax, line) {
                        (Some(links), _, _) => {
                            // The visible text over bat's colours, else the plain
                            // source; typed runs and the link face are layered below.
                            let raw = self.source_line_text(line_number);
                            let text = match (syntax, line) {
                                (None, Some(line)) => line.as_str(),
                                _ => raw.trim_end_matches(['\r', '\n']),
                            };
                            visible.clear();
                            links.write_visible(text, &mut visible, false);
                            let end = write(canvas, screen_row, 0, &visible, row_width);
                            if let Some(syntax) = syntax {
                                paint_syntax(canvas, screen_row, end, syntax, Some(links));
                            }
                            links.paint_links(canvas, screen_row);
                            end
                        }
                        (None, Some(syntax), _) => {
                            let end = write(
                                canvas,
                                screen_row,
                                0,
                                self.source_line_bytes(index),
                                row_width,
                            );
                            paint_syntax(canvas, screen_row, end, syntax, None);
                            end
                        }
                        (None, None, Some(line)) => write(canvas, screen_row, 0, line, row_width),
                        (None, None, None) => write(
                            canvas,
                            screen_row,
                            0,
                            self.source_line_bytes(index),
                            row_width,
                        ),
                    };
                    self.link_text = visible;
                    end
                };
                if let (Some(literal), Some(syntax)) = (literal, syntax) {
                    let origin = literal.indent + usize::from(truncated);
                    paint_syntax_slice(
                        canvas,
                        screen_row,
                        syntax,
                        links,
                        literal.columns.clone(),
                        origin,
                    );
                    if let Some(links) = links {
                        for link in &links.links {
                            let from = link.columns.start.max(literal.columns.start);
                            let to = link.columns.end.min(literal.columns.end);
                            if from < to {
                                canvas.patch(
                                    screen_row,
                                    origin + from - literal.columns.start,
                                    origin + to - literal.columns.start,
                                    Patch::face(&faces::LINK),
                                );
                            }
                        }
                    }
                }
                let selected = content_top + row == point_row;
                if let (Some(_), Some(matcher)) = (matched, &search_matcher) {
                    if let (Some(literal), Some(search)) = (literal, search) {
                        let occurrences = search.occurrences.occurrences_for_row(line_number);
                        let first = occurrences.partition_point(|occurrence| {
                            occurrence.end <= literal.plain_bytes.start
                        });
                        let end = occurrences.partition_point(|occurrence| {
                            occurrence.start < literal.plain_bytes.end
                        });
                        if let (Some(first), Some(last)) = (
                            occurrences.get(first).filter(|_| first < end),
                            occurrences.get(end.saturating_sub(1)),
                        ) {
                            let paints =
                                &search.occurrences.paint_spans[first.paint_start..last.paint_end];
                            super::search_ui::patch_byte_spans(
                                canvas,
                                screen_row,
                                paints,
                                0,
                                Some((literal.plain_bytes.start, literal.plain_bytes.end)),
                                false,
                            );
                        }
                    } else if self.search_identity_fact(line_number) == Some(true) {
                        if let Some(search) = search {
                            let occurrences = search.occurrences.occurrences_for_row(line_number);
                            let visible = canvas.plain().len();
                            let count = occurrences
                                .partition_point(|occurrence| occurrence.start < visible);
                            if let (Some(first), Some(last)) = (
                                occurrences.first(),
                                occurrences.get(count.saturating_sub(1)),
                            ) && count > 0
                            {
                                let paints = &search.occurrences.paint_spans
                                    [first.paint_start..last.paint_end];
                                super::search_ui::patch_byte_spans(
                                    canvas, screen_row, paints, 0, None, false,
                                );
                            }
                        }
                    } else {
                        let ranges = matcher.ranges(canvas.plain());
                        canvas.patch_chars(screen_row, &ranges, match_patch(false));
                    }
                    if let (Some(search), Some(occurrence)) = (
                        search,
                        search.and_then(|search| {
                            search
                                .occurrences
                                .selected()
                                .filter(|occurrence| occurrence.row == line_number)
                        }),
                    ) {
                        let clip = literal.map(|row| (row.plain_bytes.start, row.plain_bytes.end));
                        let spans = &search.occurrences.paint_spans
                            [occurrence.paint_start..occurrence.paint_end];
                        let projected = self
                            .search_projection_cache
                            .as_ref()
                            .and_then(|(cached_line, _, projection)| {
                                (*cached_line == line_number).then_some(projection)
                            })
                            .or_else(|| self.literal_lines.get(index));
                        match (literal, projected) {
                            (None, Some(projection)) => {
                                super::search_ui::patch_byte_spans_mapped(
                                    canvas,
                                    screen_row,
                                    spans,
                                    |start, end| projection.canvas_span_for_plain(start, end),
                                    super::search_ui::ByteSpanPatchOptions {
                                        offset: 0,
                                        selected: true,
                                    },
                                );
                            }
                            _ => super::search_ui::patch_byte_spans(
                                canvas, screen_row, spans, 0, clip, true,
                            ),
                        }
                    }
                }
                let pulse = pulse.and_then(|pulse| {
                    let columns = if truncated {
                        canvas.pulse_columns_at(
                            &pulse.needle,
                            pulse.at.map(|at| {
                                at.saturating_sub(
                                    literal.map_or_default(|row| row.characters.start),
                                )
                            }),
                        )
                    } else if literal.is_some() {
                        self.literal_lines[index].pulse_columns(part, &pulse.needle, pulse.at)
                    } else {
                        canvas.pulse_columns_at(&pulse.needle, pulse.at)
                    }?;
                    Some((pulse, columns))
                });
                if let Some(snapshot) = position_witness
                    .as_ref()
                    .map(|witness| &witness.snapshot)
                    .or(search_snapshot.as_ref())
                {
                    let source_start = self.buffer.line_starts[index];
                    let end = self
                        .buffer
                        .line_starts
                        .get(index + 1)
                        .copied()
                        .unwrap_or(self.buffer.source.len());
                    let raw = self
                        .buffer
                        .source
                        .text()
                        .ok()
                        .and_then(|text| text.get(source_start..end))
                        .unwrap_or("");
                    // Unmodified display storage is exact by immutable identity.
                    // Sanitized storage checks only the already painted prefix;
                    // clipped offscreen bytes never enter the draw-path comparison.
                    let painted = canvas.plain().len().min(raw.len());
                    let body_end = raw
                        .strip_suffix('\n')
                        .map_or(raw, |body| body.trim_suffix('\r'))
                        .len();
                    // The raw line ending is omitted by the producer. Its
                    // boundaries belong to the end of a fully proved body,
                    // including EOF after the final newline. A clipped prefix
                    // cannot establish that boundary.
                    let terminator = self
                        .buffer
                        .resource
                        .bytes
                        .get(source_start + body_end..end)
                        .filter(|tail| matches!(*tail, b"\n" | b"\r\n"));
                    let exact = literal.is_none()
                        && links.is_none()
                        && (Arc::ptr_eq(&self.buffer.source, &self.buffer.resource.bytes)
                            || self
                                .buffer
                                .resource
                                .bytes
                                .get(source_start..source_start + painted)
                                .is_some_and(|bytes| bytes == &raw.as_bytes()[..painted]));
                    canvas.capture_correspondence(
                        screen_row,
                        position_witness.as_ref(),
                        snapshot,
                        |runs| {
                            runs.clear();
                            if let Some(literal) = literal {
                                runs.extend(literal.positions.iter().cloned().map(|mut run| {
                                    run.source.start += source_start;
                                    run.source.end += source_start;
                                    run
                                }));
                            } else if exact {
                                runs.push(provenance::Run {
                                    kind: provenance::Kind::Copied,
                                    rendered: 0..painted,
                                    source: source_start..source_start + painted,
                                });
                            }
                            // Wrapped producers already supply their terminal
                            // proof. Clipped rows prove it only at the full body.
                            if exact && painted == body_end && terminator.is_some() {
                                runs.push(provenance::Run {
                                    kind: provenance::Kind::Hidden,
                                    rendered: painted..painted,
                                    source: source_start + body_end..end,
                                });
                            }
                        },
                    );
                }
                if folded {
                    let end = if truncated {
                        // The cleared cell after the source is its proved
                        // endpoint. Painting even a blank would erase it.
                        end.saturating_add(1).min(width)
                    } else {
                        end
                    };
                    let column = canvas.text(screen_row, end, " ", 1);
                    canvas.text_face(screen_row, column, "…", 1, &faces::FOLD_MARKER);
                }
                if !truncated
                    && literal.is_some_and(|row| row.continued)
                    && self.projection_width > 0
                {
                    canvas.text_face(
                        screen_row,
                        self.projection_width - 1,
                        "↩",
                        1,
                        &faces::LINE_WRAP_INDICATOR,
                    );
                }
                if !truncated && let Some(literal) = literal.filter(|row| row.indent > 0) {
                    canvas.text_face(
                        screen_row,
                        literal.indent - 1,
                        "↪",
                        1,
                        &faces::LINE_WRAP_CONTINUATION,
                    );
                }
                let under = if selected {
                    current_line.draw(
                        canvas,
                        screen_row,
                        if literal.is_some() {
                            self.projection_width
                        } else {
                            content_width
                        },
                    );
                    current_line.pulse_underlay()
                } else {
                    None
                };
                if let Some((pulse, columns)) = pulse {
                    super::pulse::paint(canvas, screen_row, pulse, now, under, Some(columns));
                }
                if truncated {
                    if self.horizontal_offset > 0 {
                        canvas.patch(
                            screen_row,
                            0,
                            1,
                            Patch::face(&faces::LINE_TRUNCATION_GUTTER),
                        );
                    }
                    if literal.is_some_and(|row| row.continued) && content_width > 0 {
                        canvas.text_face(
                            screen_row,
                            width - 1,
                            "…",
                            1,
                            &faces::LINE_TRUNCATION_INDICATOR,
                        );
                    }
                }
                if let Some((hover_row, start, end)) = self.hovered_link
                    && hover_row == local_row
                    && self
                        .visible_links
                        .iter()
                        .any(|hit| hit.row == hover_row && hit.start == start && hit.end == end)
                {
                    canvas.patch(screen_row, start, end, Patch::face(&faces::LINK_HOVER));
                }
            }
        }
        if let Some(picker) = self
            .picker
            .as_ref()
            .filter(|_| self.external_picker_rows.is_none())
        {
            let prompt = format!(
                "{SEARCH_PROMPT_STYLE}{}  Imenu: \x1b[0m",
                selection_counter(
                    picker.selected,
                    picker.matches.len(),
                    self.buffer.outline.len()
                ),
            );
            crate::tui::search_ui::draw_minibuffer_query(
                canvas,
                layout.panel.prompt,
                &prompt,
                &picker.query,
                picker.input_cursor,
            );
            let content_width = layout.panel.candidates.width.saturating_sub(1);
            let mut candidates = canvas.region(layout.panel.candidates);
            let canvas = &mut candidates;
            let list_rows = layout.panel.candidates.height;
            let start = first_visible_match(picker.matches.len(), picker.selected, list_rows);
            let matcher = Orderless::new(&picker.query);
            let label_escape_bytes = faces::OUTLINE_KEYWORD
                .ansi
                .len()
                .max(SYMBOL_STYLE.ansi.len())
                .max(faces::OUTLINE_FRONT_MATTER.ansi.len());
            for row in 0..list_rows {
                let Some(index) = picker.matches.get(start + row) else {
                    draw_result(canvas, row, "", content_width, false, &[]);
                    continue;
                };
                let symbol = &self.buffer.outline[*index];
                let selected = picker.matches.get(picker.selected) == Some(index);
                let plain = format!("{:>5}  {}", symbol.line, symbol.qualified);
                let mut colored = String::with_capacity(
                    plain.len()
                        + faces::SEARCH_LINE.ansi.len()
                        + 8
                        + (symbol.qualified_spans.len() * 2 + 2) * label_escape_bytes,
                );
                use std::fmt::Write;
                write!(
                    colored,
                    "{}{:>5}\x1b[0m  ",
                    faces::SEARCH_LINE.ansi,
                    symbol.line
                )
                .unwrap();
                super::outline_tree::write_label(symbol, true, &mut colored);
                let ranges = matcher.ranges(&plain);
                draw_result(canvas, row, &colored, content_width, selected, &ranges);
            }
        }
        if let Some(search) = self
            .mode
            .search()
            .filter(|_| self.external_picker_rows.is_none())
        {
            let first_row = layout.panel.candidates.y - layout.rects.total.y;
            let count = if self.search_work_pending() {
                0
            } else {
                search.occurrences.occurrences.len()
            };
            let prompt = format!(
                "{SEARCH_PROMPT_STYLE}{}  Isearch {}: \x1b[0m",
                selection_counter(search.occurrences.selected, count, self.buffer.total),
                if search.direction < 0 { "←" } else { "→" },
            );
            crate::tui::search_ui::draw_minibuffer_query(
                canvas,
                layout.panel.prompt,
                &prompt,
                &search.query,
                search.input_cursor,
            );
            let content_width = layout.panel.candidates.width.saturating_sub(1);
            let mut candidates = canvas.region(layout.panel.candidates);
            let canvas = &mut candidates;
            let rows = layout.panel.candidates.height;
            let first = first_visible_match(count, search.occurrences.selected, rows);
            let matcher = Orderless::new(&search.query);
            let mut styled_rows = IndexMap::default();
            for row in 0..count.saturating_sub(first).min(rows.min(canvas.height())) {
                let index = first + row;
                let occurrence = search.occurrences.at(index).unwrap();
                let line = occurrence.row;
                // The line indicator and its separator fill the digits plus
                // two cells; the result marker adds two more before them.
                let origin = self.buffer.total.max(1).ilog10() as usize + 3;
                let (text, hits) =
                    self.list_source_line(line, origin, first_row + row, 2, &mut styled_rows);
                let selected = index == search.occurrences.selected;
                let selected_spans = selected.then(|| {
                    &search.occurrences.paint_spans[occurrence.paint_start..occurrence.paint_end]
                });
                let screen_row = row;
                let indicator = line_indicator(
                    line,
                    self.buffer.total,
                    search.line_on_wrapped_side(line, Some(search.origin.line)),
                );
                let projected = self
                    .search_projection_cache
                    .as_ref()
                    .filter(|(cached_line, _, _)| *cached_line == line)
                    .map(|(_, _, projection)| projection)
                    .or_else(|| self.literal_lines.get(line - 1));
                let identity = self.search_identity_fact(line) == Some(true);
                let map_span = |start, end| {
                    projected
                        .and_then(|projection| projection.canvas_span_for_plain(start, end))
                        .or_else(|| identity.then_some((start, end)))
                };
                let map_available = projected.is_some() || identity;
                let row_occurrences = search.occurrences.occurrences_for_row(line);
                draw_line_result_occurrence(
                    canvas,
                    screen_row,
                    &indicator,
                    &text,
                    &matcher,
                    content_width,
                    super::search_ui::LineResultOptions {
                        selected,
                        match_occurrences: map_available.then_some(
                            super::search_ui::MatchOccurrences {
                                occurrences: row_occurrences,
                                paint_spans: search.occurrences.paint_spans.as_slice(),
                            },
                        ),
                        selected_spans,
                        map_span: map_available.then_some(
                            &map_span as &dyn Fn(usize, usize) -> Option<(usize, usize)>,
                        ),
                    },
                );
                self.visible_links
                    .extend(hits.into_iter().filter_map(|mut hit| {
                        hit.end = hit.end.min(canvas.width());
                        (hit.start < hit.end).then_some(hit)
                    }));
            }
            for row in count.saturating_sub(first).min(rows)..rows {
                draw_result(canvas, row, "", content_width, false, &[]);
            }
        }
        self.draw_footer(canvas, &layout);
        Ok(())
    }

    /// Show this window's view under `visit`, the raw spelling its window
    /// visits (window plan, =decision-resource-alias-identity=): its link
    /// path, mark key and modeline label; the interpretation stays shared.
    pub(super) fn visit_as(&mut self, visit: &Path) {
        if self.buffer.resource.identity.is_none()
            || self.buffer.path.as_os_str() == visit.as_os_str()
        {
            return;
        }
        // The label names the resolved file, the same for every spelling;
        // the modeline's path segments name the spelling.
        self.buffer.path = visit.to_owned();
    }

    fn modeline_text(&mut self, width: usize, selections: usize) -> &str {
        self.modeline.text_with_options(
            &self.buffer.path_label,
            self.buffer.major_mode,
            width,
            super::modeline::ModelineOptions {
                resource_path: super::modeline::spelling(&self.buffer.path, &self.buffer.resource),
                resource: Some(&self.buffer.resource),
                stale: self.buffer.resource.stale(),
                selections,
                ..super::modeline::ModelineOptions::default()
            },
        )
    }

    fn draw_footer(&mut self, canvas: &mut Canvas, layout: &FrameLayout) {
        let rect = layout.rects.modeline;
        let footer = self.modeline_text(rect.width, layout.selections.into());
        canvas.region(rect).text(0, 0, footer, rect.width);
    }

    /// Line `index` of the source, without its line ending.
    fn source_line_bytes(&self, index: usize) -> &str {
        let start = self.buffer.line_starts[index];
        let end = self
            .line_starts
            .get(index + 1)
            .copied()
            .unwrap_or(self.buffer.source.len());
        let text = self
            .buffer
            .source
            .text()
            .ok()
            .and_then(|text| text.get(start..end))
            .unwrap_or_else(|| std::str::from_utf8(&self.buffer.source[start..end]).unwrap_or(""));
        text.strip_suffix('\n')
            .map_or(text, |text| text.trim_suffix('\r'))
    }
}

/// Symbol names in the outline and imenu.
const SYMBOL_STYLE: FaceId = faces::OUTLINE_SYMBOL;

/// Colour columns `..end` of `row`, already holding the row's plain ASCII
/// text, from the prepared syntax runs.
fn paint_syntax<C: canvas::RowCanvas>(
    canvas: &mut C,
    row: usize,
    end: usize,
    syntax: SyntaxRow<'_>,
    links: Option<&CommentLinks>,
) {
    paint_syntax_slice(canvas, row, syntax, links, 0..end, 0);
}

fn paint_syntax_slice<C: canvas::RowCanvas>(
    canvas: &mut C,
    row: usize,
    syntax: SyntaxRow<'_>,
    links: Option<&CommentLinks>,
    columns: Range<usize>,
    origin: usize,
) {
    let shown = |byte| links.map_or(byte, |links| links.shown_column(byte));
    let first = syntax
        .runs
        .partition_point(|run| shown(run.end as usize) <= columns.start);
    for run in syntax.runs[first..]
        .iter()
        .take_while(|run| shown(run.start as usize) < columns.end)
    {
        // Runs are source bytes; a linked row draws fewer columns.
        let (from, to) = match links {
            Some(links) => (
                links.shown_column(run.start as usize),
                links.shown_column(run.end as usize),
            ),
            None => (run.start as usize, run.end as usize),
        };
        let from = from.max(columns.start);
        let to = to.min(columns.end);
        if from >= to {
            continue;
        }
        let Some(face) = syntax.faces.get(usize::from(run.face)) else {
            continue;
        };
        let color = |canvas: &mut C, id: u16| match id {
            // Colour 0 is the terminal default; the others are the chunk's.
            0 | pere_render::Face::DEFAULT_COLOR => canvas::DEFAULT_COLOR,
            _ => syntax
                .colors
                .get(usize::from(id))
                .map_or(canvas::DEFAULT_COLOR, |rgb| canvas.palette_rgb(*rgb)),
        };
        let style = Style {
            fg: color(canvas, face.fg),
            bg: color(canvas, face.bg),
            attrs: face.attrs,
        };
        canvas.set_style(
            row,
            origin + from - columns.start,
            origin + to - columns.start,
            style,
        );
    }
}

impl super::ModelineData for SourceView {
    fn modeline_resource_path(&self) -> Option<&Path> {
        super::modeline::spelling(&self.buffer.path, &self.buffer.resource)
            .filter(|path| path.is_absolute())
    }
    fn modeline_revision(&self) -> Option<&str> {
        self.buffer.resource.revision.as_deref()
    }
    fn modeline_cache(&mut self) -> Option<&mut super::ModelineCache> {
        Some(&mut self.modeline)
    }
    fn modeline_stale(&self) -> bool {
        self.resource.stale()
    }
    fn modeline_mode(&self) -> &'static MajorMode {
        self.buffer.major_mode
    }

    fn modeline_path(&self) -> &str {
        &self.buffer.path_label
    }
}

impl super::PositionData for SourceView {
    fn position_path(&self) -> &Path {
        &self.buffer.path
    }

    fn position_key(&self) -> (bool, usize) {
        if self.tree_only() {
            (true, self.tree.cursor)
        } else {
            (false, self.point)
        }
    }

    fn position_label_into(&self, label: &mut String) {
        use std::fmt::Write;
        let _ = if self.tree_only() {
            write!(
                label,
                "{}/{}",
                if self.buffer.outline.is_empty() {
                    0
                } else {
                    self.tree.cursor + 1
                },
                self.tree_levels.len()
            )
        } else {
            write!(label, "{}/{}", self.point, self.buffer.total)
        };
    }

    fn modified_label(&self) -> Option<&str> {
        self.buffer.modified_label.as_deref()
    }

    fn link_pulse_line(&self) -> Option<usize> {
        self.link_flash.as_ref().map(|pulse| pulse.line)
    }
}

impl SourceView {
    pub(super) fn position_notice_allowed(&self) -> bool {
        self.search().is_none() && self.tree_search().is_none() && self.picker.is_none()
    }
}

impl PointMotion for SourceView {
    fn point_motion_started(&mut self) {
        self.cursor_visibility.explicit_motion();
    }

    fn prepare_page(&mut self, delta: isize) {
        let Some(window) = self.projection_window.as_ref() else {
            return;
        };
        let shift = delta.signum() * self.viewport() as isize;
        let first = self
            .frame_layout()
            .content_top(self.top)
            .saturating_add_signed(shift)
            .min(self.visible.len.saturating_sub(1));
        let Some(lines) = self.viewport_lines_at(first) else {
            return;
        };
        if window.start > lines.start || lines.end > window.end {
            self.project_window(lines);
        }
    }
    fn motion_options(&self) -> MotionOptions {
        MotionOptions::TEXT
    }

    /// Rows are the visible projection, including literal continuations.
    fn window_rows(&self) -> WindowRows {
        WindowRows {
            point: self.visible_row(),
            top: self.frame_layout().content_top(self.top) as isize,
            start: 0,
            end: self.visible.len,
            height: self.viewport(),
        }
    }

    fn set_window_rows(&mut self, rows: WindowRows, moved: Moved) {
        let top = self
            .frame_layout()
            .logical_top(rows.top.max(0) as usize, rows.point, moved);
        let viewport_changed = top != self.top;
        self.clear_hover();
        self.top = top;
        if rows.point != self.visible_row() {
            self.point = self.visible.line_at(rows.point).unwrap_or(1);
            let part = self.visible.part_at(rows.point);
            self.point_part = Some((self.point, part));
            let column = self
                .literal_columns
                .get(self.point.saturating_sub(1))
                .map_or(1, |columns| columns[part]);
            self.set_source_column(self.point, column);
        }
        // Point motion within this viewport changes no syntax demand, including
        // displayed-row moves and interiors of wide glyphs or tabs.
        if viewport_changed {
            self.request_visible();
        }
    }

    fn recenter_cycle(&mut self) -> &mut RecenterCycle {
        &mut self.recenter
    }
}

/// The tree-sitter symbols as the source window's outline.
impl OutlineMotion for SourceView {
    fn outline_levels(&self) -> &dyn OutlineLevels {
        self.buffer.outline.as_ref()
    }

    fn entry_at_point(&self) -> Option<usize> {
        self.current_symbol_index()
    }

    fn point_on_entry(&self, entry: usize) -> bool {
        self.point == self.buffer.outline[entry].line
    }

    fn entry_row(&self, entry: usize) -> Option<usize> {
        self.visible.row_of(self.buffer.outline.get(entry)?.line)
    }

    /// A symbol ends on its own last line, before any text between it and
    /// the next symbol.
    fn subtree_end_row(&self, entry: usize) -> Option<usize> {
        let last = self
            .visible
            .nearest(self.buffer.outline.get(entry)?.end_line)?;
        Some(self.visible.row_of(last)? + 1)
    }

    /// The zoomed symbol's subtree while zoomed.
    fn entry_range(&self) -> std::ops::Range<usize> {
        match self.zoom {
            Some(zoom) => zoom..self.buffer.outline.subtree_end(zoom),
            None => 0..self.buffer.outline.len(),
        }
    }

    fn go_to_entry(&mut self, entry: usize) {
        self.show_line_with_mark(self.buffer.outline[entry].line);
    }

    /// Up from the zoomed symbol zooms out to its parent, or widens.
    fn zoom_out_from(&mut self, entry: usize, parent: Option<usize>) -> bool {
        if self.zoom != Some(entry) {
            return false;
        }
        match parent {
            Some(parent) => self.zoom_to(parent),
            None => self.widen_zoom(),
        }
        true
    }
}

/// A source view narrows to a symbol (its zoom): the symbol at point, or
/// the symbol tree's selected entry while the tree shows.
impl Narrowing for SourceView {
    fn narrowed(&self) -> bool {
        SourceView::narrowed(self)
    }

    fn narrow_to_subtree(&mut self) -> Result<(), String> {
        let index = if self.tree_only() {
            self.set_tree_only(false);
            self.tree_projection.node(self.tree.cursor)
        } else {
            self.current_symbol_index()
        };
        let index = index.ok_or_else(|| "No symbol at point".to_owned())?;
        self.zoom_to(index);
        Ok(())
    }

    fn widen(&mut self) -> Result<(), String> {
        self.set_tree_only(false);
        self.widen_zoom();
        Ok(())
    }
}

impl buffer::LineLinks for SourceView {
    fn link_at_point(&self) -> Option<buffer::SelectedLink> {
        if self.tree_only() {
            return None;
        }
        let (raw, start) = source_link_line(self)?;
        let raw = raw.trim_end_matches(['\r', '\n']);
        let point = self.source_point()?;
        let byte = point.byte().checked_sub(start)?;
        let links = CommentLinks::parse_with_syntax(raw, 0, self.buffer.comment_link_syntax);
        buffer::link_at_position(
            &links.links,
            Some(byte),
            byte,
            point.affinity() == crate::document::Affinity::After,
            |link| {
                (
                    (link.shown.start, link.shown.end),
                    (link.source.start, link.source.end),
                )
            },
        )
        .map(|link| buffer::SelectedLink {
            anchor: false,
            target: pere_text::sanitize_text(std::borrow::Cow::Borrowed(&link.target)).into_owned(),
            prepared_offset: None,
        })
    }

    fn first_link_on_line(&self) -> Option<buffer::SelectedLink> {
        if self.tree_only() {
            return None;
        }
        let row_index = self
            .point_part
            .filter(|(line, _)| *line == self.point)
            .map(|(_, part)| part)
            .unwrap_or_else(|| self.visible.part_at(self.visible_row()));
        let row_columns = self
            .literal_lines
            .get(self.point.saturating_sub(1))
            .and_then(|line| line.rows.get(row_index))
            .map(|row| row.columns.clone())
            .unwrap_or_else(|| 0..self.frame_layout().rects.body.width);
        CommentLinks::parse_with_syntax(
            self.source_line_bytes(self.point - 1),
            0,
            self.buffer.comment_link_syntax,
        )
        .links
        .into_iter()
        .find(|link| link.columns.start < row_columns.end && row_columns.start < link.columns.end)
        .map(|link| buffer::SelectedLink {
            anchor: false,
            target: pere_text::sanitize_text(std::borrow::Cow::Borrowed(&link.target)).into_owned(),
            prepared_offset: None,
        })
    }
}

impl buffer::PresentedLinks for SourceView {
    fn presented_link(
        &self,
        mouse: MouseEvent,
        layout: FrameLayout,
        target: MouseTarget,
    ) -> Option<buffer::SelectedLink> {
        if self.tree_only() {
            return None;
        }
        let hit = if self.search().is_some() && layout.candidate_input(mouse, target) {
            self.link_hit_at(mouse)
        } else if layout.panel_input(target) {
            None
        } else {
            link_pointer(mouse, layout, target).and_then(|mouse| self.link_hit_at(mouse))
        };
        hit.map(|hit| buffer::SelectedLink {
            anchor: false,
            target: hit.target.clone(),
            prepared_offset: None,
        })
    }
}

fn source_link_line(view: &SourceView) -> Option<(&str, usize)> {
    let start = *view.buffer.line_starts.get(view.point.checked_sub(1)?)?;
    let end = view
        .buffer
        .line_starts
        .get(view.point)
        .copied()
        .unwrap_or(view.buffer.resource.bytes.len());
    Some((view.buffer.resource.text().ok()?.get(start..end)?, start))
}

impl buffer::StorePoint for SourceView {
    fn link_supported(&self) -> bool {
        super::store_link::source_supported(
            self.buffer.major_mode,
            &self.buffer.path,
            &self.buffer.resource,
        )
        .is_ok()
    }
    fn editor_supported(&self) -> bool {
        let path = self
            .buffer
            .resource
            .origin
            .as_ref()
            .map_or(self.buffer.path.as_path(), |origin| origin.path.as_path());
        super::external::editor_source_supported(path, &self.buffer.resource)
    }
    /// Point's line and character column in the physical file behind this
    /// resource; generated resources without one have no location.
    fn editor_location(&self) -> Option<super::external::editor::Request> {
        if !self.resource.has_physical_origin() {
            return None;
        }
        let path = self
            .resource
            .origin
            .as_ref()
            .map_or(&self.buffer.path, |origin| &origin.path);
        Some(super::external::editor::Request {
            path: path.clone(),
            line: self.point,
            column: self.editor_column(),
        })
    }
    /// A source buffer has no headings: point's line only, or with the
    /// tree focused the selected symbol's line, as accepting it would land.
    fn point_place(&self) -> Option<buffer::PointPlace> {
        let line = if self.tree_only() {
            match self.tree_projection.node(self.tree.cursor) {
                Some(node) => self.buffer.outline.get(node)?.line,
                None => 1,
            }
        } else {
            self.point
        };
        Some(buffer::PointPlace {
            path: self.mark_key().0,
            resource: self.buffer.resource.clone(),
            line,
            heading: None,
        })
    }
}

impl super::selectable::Selectable for SourceView {
    /// Point's exact position, or with the tree focused the start of the
    /// selected symbol's line, with the symbol path around it.
    fn selectable(
        &self,
        _path: &Path,
        _revision: Option<&str>,
    ) -> Result<super::selectable::AtPoint, &'static str> {
        if self.buffer.resource.revision.is_some() {
            return Err("A file revision cannot be selected");
        }
        let (line, position) = if self.tree_only() {
            let line = match self.tree_projection.node(self.tree.cursor) {
                Some(node) => {
                    self.buffer
                        .outline
                        .get(node)
                        .ok_or(super::selectable::NOTHING_HERE)?
                        .line
                }
                None => 1,
            };
            let start = line
                .checked_sub(1)
                .and_then(|index| self.buffer.line_starts.get(index))
                .copied()
                .ok_or(super::selectable::NOTHING_HERE)?;
            let position = crate::position::LiteralPosition::new(
                &self.buffer.resource,
                start,
                crate::document::Affinity::Before,
            );
            (line, position)
        } else {
            (self.point, self.source_point())
        };
        let position = position.ok_or("Point has no exact position in an unchanged file")?;
        Ok(super::selectable::AtPoint::Position(
            super::selectable::Position {
                path: self.mark_key().0,
                position,
                outline_path: super::selectable::symbol_path(&self.buffer.outline, line),
                entry_id: None,
            },
        ))
    }
    /// The file the view shows.
    fn implicit_exit_target(&self) -> Option<super::selectable::ExitTarget<'_>> {
        Some(super::selectable::ExitTarget::File(&self.buffer.resource))
    }
}

impl super::point_information::PointInformation for SourceView {
    fn point_information(&self) -> Option<super::point_information::Source<'_>> {
        self.major_mode.language_server()?;
        if self.input_mode().is_some() || self.tree_only() {
            return None;
        }
        let position = self.point_position.as_ref().filter(|position| {
            position.belongs_to(&self.buffer.resource)
                && self
                    .buffer
                    .line_starts
                    .partition_point(|start| *start <= position.byte())
                    .max(1)
                    == self.point
        })?;
        let resource = position.resource();
        if resource.revision.is_some() {
            return None;
        }
        let path = resource.backing_path.as_deref()?;
        if resource
            .text()
            .ok()?
            .get(position.byte()..)?
            .chars()
            .next()?
            .is_whitespace()
        {
            return None;
        }
        Some(super::point_information::Source {
            mode: self.major_mode,
            path,
            position,
        })
    }
}

impl buffer::TreeLabelReadiness for SourceView {
    fn tree_label_result_ready(&self) -> bool {
        self.tree_label_work.result_ready()
    }

    fn poll_tree_labels(&mut self) -> bool {
        SourceView::poll_tree_labels(self)
    }
}

impl buffer::BufferFacts for SourceView {
    fn major_mode(&self) -> &'static MajorMode {
        self.buffer.major_mode()
    }
    fn resource(&self) -> &Arc<ResourceData> {
        self.buffer.resource()
    }
}

impl buffer::ModeRuntimeOwner for SourceView {
    fn mode_runtime(&self) -> &Runtime {
        &self.buffer.runtime
    }
}

impl buffer::SelectedView for SourceView {
    fn line_wrap_owner(&mut self) -> Option<&mut dyn LineWrapOwner> {
        Some(self)
    }

    fn outline_unavailable(&self) -> Option<&str> {
        self.tree_unavailable_message()
    }

    fn claim_diagnostics(&self) -> Option<&[String]> {
        self.buffer.diagnostics.claim()
    }
    fn scroll_body_enabled(&self) -> bool {
        self.input_mode().is_none()
    }
    fn selected_input_mode(&self) -> Option<super::keymap::Mode> {
        self.input_mode()
    }
    fn selected_search_command(
        &mut self,
        command: Option<super::keymap::Command>,
        key: Option<KeyEvent>,
        paste: Option<&str>,
    ) -> bool {
        self.search_input_command(command, key, paste)
    }
    fn selected_named_command(&mut self, command: super::keymap::Command) -> bool {
        self.named_input_command(command)
    }
    fn body_mouse(
        &mut self,
        mouse: MouseEvent,
        layout: FrameLayout,
        target: MouseTarget,
        point: Option<super::motion::VisualPoint>,
    ) -> buffer::BodyMouse {
        // Only keys close the view; the shared path has already taken links.
        self.handle_in_with_position(Event::Mouse(mouse), Some((layout, target)), point);
        let link = self.take_pending_link().is_some();
        buffer::BodyMouse {
            redraw: true,
            stop: !link && self.input_mode().is_none(),
        }
    }
    fn link_flash(&self) -> &Option<super::LinkPulse> {
        &self.link_flash
    }
    fn link_flash_mut(&mut self) -> &mut Option<super::LinkPulse> {
        &mut self.link_flash
    }
}

impl buffer::InteractionReadiness for SourceView {
    fn interaction_task_pending(&self) -> bool {
        self.search_work_pending()
    }
    fn interaction_pending(&self) -> bool {
        self.search_work_pending()
            || !self.projection_covers_viewport()
            || (self.highlighting && !self.first_viewport_ready())
    }
}

impl buffer::StyledRows for SourceView {
    fn geometry_pending(&self) -> bool {
        !self.projection_covers_viewport() || self.literal_style_job.is_some()
    }

    fn visible_rows_styled(&mut self) -> bool {
        self.poll_preparation();
        if !self.projection_covers_viewport() {
            return false;
        }
        if !self.highlighting {
            // Suspended, or the worker could not start: rows stay plain.
            return true;
        }
        self.first_viewport_ready()
    }
}

impl buffer::PickerPanel for SourceView {
    fn set_picker(&mut self, picker: Option<buffer::PickerRows>) {
        let was_previewing = self.previewing();
        self.current_line_highlight.set_picker(picker);
        if picker.is_none_or(|picker| !picker.contents_only) {
            self.start_outline();
        }
        let rows = picker.map(|picker| picker.rows);
        let contents_only = picker.is_none_or(|picker| picker.contents_only);
        if self.external_picker_rows == rows && self.picker_contents_only == contents_only {
            return;
        }
        self.external_picker_rows = rows;
        self.picker_contents_only = contents_only;
        self.top = self.top.min(self.max_top());
        let demand = if self.previewing() {
            HighlightDemand::Visible
        } else if was_previewing {
            HighlightDemand::FullCache
        } else {
            self.worker_setup.demand
        };
        self.request_visible_with_demand(demand);
    }
}

impl CurrentLine for SourceView {
    fn current_line_highlight(&mut self) -> &mut CurrentLineHighlight {
        &mut self.current_line_highlight
    }

    fn point_line(&self) -> usize {
        self.visible_row() + 1
    }

    fn line_context(&self) -> LineContext {
        if self.frame_layout().companion.is_some() {
            LineContext::Companion
        } else if self.tree_only() {
            LineContext::Hidden
        } else if self.previewing() {
            LineContext::Picker
        } else {
            LineContext::Normal
        }
    }

    fn contents_searching(&self) -> bool {
        self.mode.search().is_some() && self.external_picker_rows.is_none()
    }
}

impl super::motion::CursorWindow for SourceView {
    fn point_validity(&self) -> Option<super::interaction_diagnostics::PointValidity> {
        Some(super::interaction_diagnostics::PointValidity {
            stored: self.point_position.is_some(),
            snapshot_matches: self
                .point_position
                .as_ref()
                .is_some_and(|position| position.belongs_to(&self.buffer.resource)),
            in_projected_row: self.character_hit().is_some(),
            physical_origin: self
                .source_point()
                .is_some_and(|point| point.resource().has_physical_origin()),
        })
    }

    fn horizontal_reveal_finished(&mut self) {
        self.horizontal_hold = None;
    }
    fn reveal_horizontal_row_edge(
        &mut self,
        stop: &super::cursor_motion::OwnedStop,
        end: bool,
    ) -> bool {
        self.reveal_horizontal_row_edge_at(stop, end)
    }
    fn reveal_horizontal_neighbor(
        &mut self,
        stop: &super::cursor_motion::OwnedStop,
        forward: bool,
    ) -> Option<isize> {
        self.reveal_horizontal_neighbor_at(stop, forward)
    }
    fn underlying_point(&self) -> Option<super::cell_map::Hit> {
        self.source_point().map(|point| super::cell_map::Hit {
            byte: point.byte(),
            affinity: point.affinity(),
        })
    }
    fn visibility_state(&mut self) -> Option<&mut super::cursor_visibility::CursorVisibility> {
        Some(&mut self.cursor_visibility)
    }
    fn project_anchor(&self, anchor: super::cell_map::Hit) -> super::cursor_visibility::Projection {
        use super::cursor_visibility::{ProjectedPoint, Projection};
        let line = self
            .buffer
            .line_starts
            .partition_point(|start| *start <= anchor.byte)
            .max(1);
        if self.visible.row_of(line).is_some() {
            return Projection::Visible { cell: None };
        }
        self.visible
            .nearest(line)
            .and_then(|line| self.buffer.line_starts.get(line - 1))
            .map_or(Projection::Unavailable, |byte| Projection::Hidden {
                proxy: ProjectedPoint {
                    hit: super::cell_map::Hit {
                        byte: *byte,
                        affinity: crate::document::Affinity::Before,
                    },
                    cell: None,
                },
            })
    }
    fn install_visibility_anchor(&mut self, hit: super::cell_map::Hit) {
        self.install_source_anchor(hit);
    }
    fn character_hit(&self) -> Option<super::cell_map::Hit> {
        if self.tree_visible {
            return None;
        }
        let point = self.source_point()?;
        Some(super::cell_map::Hit {
            byte: point.byte(),
            affinity: point.affinity(),
        })
    }
    fn visual_point(&self) -> Option<&super::motion::VisualPoint> {
        self.visual_point.as_ref()
    }
    fn cell_point_valid(&self, point: &super::motion::VisualPoint) -> bool {
        let current = self.position_witness(point.witness.buffer, self.frame_layout());
        let Some(row) = point.content_row(&current) else {
            return false;
        };
        self.visible
            .line_at(row)
            .is_some_and(|line| self.cell_position_valid(line, point.target.hit))
    }
    fn put_cell_point(&mut self, point: super::motion::VisualPoint) {
        self.horizontal_hold = None;
        if !self.cell_point_valid(&point) {
            return;
        }
        let Some(position) = crate::position::LiteralPosition::new(
            &self.buffer.resource,
            point.target.hit.byte,
            point.target.hit.affinity,
        ) else {
            return;
        };
        let row = point.witness.top + point.target.row - point.witness.body.y;
        let Some(line) = self.visible.line_at(row) else {
            return;
        };
        let top = self.top;
        if !self.install_source_anchor(point.target.hit) {
            return;
        }
        self.top = top;
        self.point = line;
        self.point_part = Some((line, self.visible.part_at(row)));
        self.point_position = Some(position);
        self.keep_point_visible();
        self.visual_point = Some(point);
    }
    #[cfg(test)]
    fn character_point(&self) -> Option<(&str, usize)> {
        if self.tree_visible {
            return None;
        }
        Some((
            self.buffer.resource.text().ok()?,
            self.source_point()?.byte(),
        ))
    }
    fn paragraph_lines(&self) -> &'static dyn pere_core::mode::ParagraphLines {
        crate::mode::ModeCapabilities::paragraph_lines(self.major_mode())
    }
    fn buffer_text(&self) -> Option<&str> {
        if self.tree_visible {
            return None;
        }
        self.buffer.resource.text().ok()
    }
    fn put_character_point(&mut self, byte: usize) {
        self.install_source_anchor(super::cell_map::Hit {
            byte,
            affinity: crate::document::Affinity::Before,
        });
    }
}

impl super::window::WindowInput for SourceView {}

impl super::window::WindowPaint for SourceView {
    fn retained_link_hits(&mut self) -> Option<&mut Vec<LinkHit>> {
        Some(&mut self.visible_links)
    }
    fn reconcile_cursor(
        &mut self,
        layout: FrameLayout,
        buffer: Option<super::buffer_store::BufferId>,
    ) {
        if let Some(buffer) = buffer {
            let witness = self.position_witness(buffer, layout);
            super::motion::reconcile_visibility(self, &witness);
        }
    }
    fn projected_cursor(
        &self,
        layout: FrameLayout,
        buffer: Option<super::buffer_store::BufferId>,
    ) -> Option<super::canvas::CursorRequest> {
        if self.tree_visible || self.external_picker_rows.is_some() {
            return None;
        }
        let row = self.visible_row();
        let relative = row.checked_sub(layout.content_top(self.top))?;
        if relative >= layout.rects.body.height {
            return None;
        }
        let position = self.source_point()?;
        let witness = self.position_witness(buffer?, layout);
        let hit = super::cell_map::Hit {
            byte: position.byte(),
            affinity: position.affinity(),
        };
        if let Some(target) = self
            .visual_point
            .as_ref()
            .and_then(|point| point.projected(&witness, hit))
        {
            return Some(super::canvas::CursorRequest {
                witness,
                row: target.row,
                point: hit,
                boundary: super::canvas::CursorBoundary::Cell(target.column),
            });
        }
        Some(super::canvas::CursorRequest {
            witness,
            row: layout.rects.body.y + relative,
            point: super::cell_map::Hit {
                byte: position.byte(),
                affinity: position.affinity(),
            },
            boundary: super::canvas::CursorBoundary::Source {
                byte: position.byte(),
                affinity: position.affinity(),
            },
        })
    }
    fn companion_focused(&self) -> bool {
        self.tree_visible
    }
    fn paint_leaf(
        &mut self,
        canvas: &mut Canvas,
        layout: super::window::FrameLayout,
        now: Instant,
    ) -> io::Result<()> {
        self.draw_leaf(canvas, layout, now)
    }
    fn tree_paint_state(
        &self,
        layout: &FrameLayout,
        buffer: Option<super::buffer_store::BufferId>,
    ) -> Option<(super::cell_map::PaintWitness, [u64; 6])> {
        if self.tree_search().is_some() || self.tree_projection_dirty {
            return None;
        }
        let mut witness = self.paint_witness(buffer, *layout);
        witness.top = self.tree.top;
        Some((
            witness,
            [
                self.outline_generation,
                u64::from(self.outline_ready),
                self.tree.cursor as u64,
                self.tree.range_start as u64,
                self.tree.range_end as u64,
                u64::from(self.tree_visible),
            ],
        ))
    }
    fn header_paint(&mut self, now: Instant) -> Option<(super::cell_map::PaintOwner, u64)> {
        self.with_header(|header, view| header.paint_identity(view, now))
    }
    fn modeline_paint(
        &mut self,
        layout: &FrameLayout,
    ) -> Option<(super::cell_map::PaintOwner, u64)> {
        self.modeline_text(layout.rects.modeline.width, layout.selections.into());
        Some(self.modeline.paint_identity())
    }
    fn body_paint(
        &mut self,
        layout: &FrameLayout,
        buffer: Option<super::buffer_store::BufferId>,
        now: Instant,
    ) -> Option<(super::cell_map::BodyPaint, Option<usize>)> {
        // Rows that a pulse, search, picker or reshaping job may change are
        // painted every frame. Installed highlighting changes the revision.
        if self.tree_only()
            || self.picker.is_some()
            || self.mode.search().is_some()
            || self
                .link_flash
                .as_ref()
                .is_some_and(|pulse| !pulse.finished(now))
            || self.projection_job.is_some()
            || self.literal_style_job.is_some()
        {
            return None;
        }
        let point_row = self
            .visible_row()
            .checked_sub(layout.content_top(self.top))
            .filter(|row| *row < layout.rects.body.height);
        let decoration = Some(self.current_line_frame_in(layout.active));
        let paint = super::cell_map::BodyPaint {
            witness: self.paint_witness(buffer, *layout),
            decoration,
            search: None,
            hover: self.hovered_link,
            revisions: [
                self.paint_revision,
                self.highlight_epoch as u64,
                u64::from(self.highlighting),
                self.theme_generation,
                self.outline_generation,
                self.projection_width as u64 | u64::from(self.truncated()) << 63,
            ],
        };
        Some((paint, point_row))
    }
}

impl super::window::CompanionView for SourceView {
    fn tree_motion(&mut self) -> Option<TreeWindow<'_>> {
        Some(self.symbol_tree())
    }
    fn companion(&self) -> Option<&Companion> {
        Some(&self.tree)
    }
    fn companion_mut(&mut self) -> Option<&mut Companion> {
        Some(&mut self.tree)
    }
    fn tree_focused(&self) -> bool {
        self.tree_only()
    }
    fn set_tree_focus(&mut self, tree: bool) {
        self.set_tree_only(tree);
    }
    fn companion_suspended(&self) -> bool {
        self.external_picker_rows.is_some()
    }
    fn set_tree_share(&mut self, share: Option<super::window::TreeShare>) -> bool {
        if self.tree_share == share {
            return false;
        }
        self.tree_share = share;
        self.resize(self.width, self.height);
        true
    }
    fn pointer_window(&mut self, tree: Option<bool>) -> bool {
        self.pointer_tree = tree;
        tree == Some(true) && buffer::LinkHover::clear_link_hover(self)
    }
    fn can_summon(&mut self) -> bool {
        let message = buffer::SelectedView::outline_unavailable(self).map(str::to_owned);
        !buffer::outline_notice(message, &mut self.echo_message)
    }
    fn ensure_companion(&mut self) {
        self.refresh_companion_projection();
    }
    fn companion_beside(&self) -> bool {
        self.frame_layout().companion.is_some()
    }
    fn companion_height(&self) -> usize {
        self.tree_rows()
    }
    fn companion_label_end(&self, entry: usize) -> Option<usize> {
        (entry < self.tree_levels.len()).then(|| {
            SourceTreeEntries {
                projection: &self.tree_projection,
                symbols: self.buffer.outline.as_ref(),
                lines: &self.tree_lines,
                labels: &self.tree_labels,
                ready: self.tree.search_ready(),
                folded: &self.folded,
            }
            .label_end(entry)
        })
    }
    fn contents_entry(&self) -> Option<usize> {
        super::outline_tree::following_entry(
            self.buffer.outline.as_ref(),
            self.point,
            self.current_symbol_index(),
        )
        .map(|node| self.tree_projection.entry(node))
    }
    fn selected_row(&mut self, entry: usize) -> Option<usize> {
        let line = match self.tree_projection.node(entry) {
            Some(node) => self.buffer.outline.get(node)?.line,
            None => 1,
        };
        self.reveal_line(line);
        self.visible.row_of(line)
    }
    fn contents_mark(&self) -> Option<super::Mark> {
        Some(self.current_mark().into())
    }
    fn origin_row(&mut self, origin: super::Mark) -> Option<usize> {
        self.reveal_line(origin.source_line);
        self.visible.row_of(origin.source_line)
    }
    fn push_origin(&mut self, origin: super::Mark) {
        self.push_mark(SourceMark {
            exact: origin
                .exact
                .as_ref()
                .and_then(crate::position::SnapshotPosition::literal)
                .cloned(),
            line: origin.source_line,
            column: origin.source_column,
            screen_offset: origin.screen_offset,
        });
    }
}

/// The pointer at `mouse` as painted ordinary source links read it: their
/// columns are local to the window body, while their rows already use
/// window-local coordinates. `None` off the body.
fn link_pointer(mouse: MouseEvent, layout: FrameLayout, target: MouseTarget) -> Option<MouseEvent> {
    layout
        .body_input(target)
        .and_then(|body| body.content_offset(mouse.column as usize, mouse.row as usize))
        .map(|(column, _)| MouseEvent {
            column: column as u16,
            ..mouse
        })
}

impl buffer::LinkHover for SourceView {
    fn hover_link(&mut self, mouse: MouseEvent, layout: FrameLayout, target: MouseTarget) -> bool {
        if self.tree_only()
            || !matches!(target, MouseTarget::Window(_))
            || layout.panel_input(target)
        {
            return self.clear_link_hover();
        }
        match link_pointer(mouse, layout, target) {
            Some(mouse) => self.update_hover(mouse),
            None => self.clear_hover(),
        }
    }
    fn hover_state(&mut self) -> buffer::HoverState<'_> {
        buffer::HoverState {
            link: &mut self.hovered_link,
            header: &mut self.header,
            echo: &mut self.echo_message,
        }
    }
    fn link_hover_echo(&self) -> Option<&str> {
        self.hovered_link.and(self.echo_message())
    }
    fn hover_title(&self) -> Option<super::hover_title::Source<'_>> {
        let (row, start, end) = self.hovered_link?;
        let hit = self
            .visible_links
            .iter()
            .find(|hit| hit.row == row && hit.start == start && hit.end == end)?;
        let echo = self
            .echo_message
            .as_ref()
            .filter(|echo| echo.kind() == super::message_log::EchoKind::Transient)?;
        if &**echo != hit.target.as_str() {
            return None;
        }
        Some(super::hover_title::Source {
            target: echo,
            path: &self.path,
            resource: &self.buffer.resource,
            document: None,
            offset: None,
        })
    }
}

impl buffer::WindowRestore for SourceView {
    fn capture_return_window(&mut self) -> super::navigation::WindowPreparation {
        SourceView::capture_return_window(self)
    }
}

impl buffer::Fit for SourceView {
    fn frame_layout(&self) -> super::window::FrameLayout {
        SourceView::frame_layout(self)
    }

    fn fitted(&self) -> (usize, usize) {
        (self.width, self.height)
    }

    fn fit(&mut self, width: usize, height: usize) {
        self.restyle();
        if (self.width, self.height) != (width, height) {
            self.resize(width, height);
        } else if !self.tree_only() {
            // A companion can change the body width without changing the
            // outer window. Prepare that geometry at the existing fit gate.
            self.project_rows(self.frame_layout().rects.body.width);
        }
    }
}

impl buffer::LandOnMark for SourceView {
    fn land_on_mark(&mut self, mark: &FileMark) -> bool {
        self.restore_external_mark(mark.source_mark());
        self.place_source_jump();
        true
    }
    fn restore_on_mark(&mut self, mark: &FileMark) -> bool {
        self.restore_external_mark(mark.source_mark());
        true
    }
}

impl buffer::BufferMarks for SourceView {
    fn own_marks(&self) -> Vec<super::Mark> {
        self.buffer
            .marks
            .snapshot()
            .into_iter()
            .map(|mark| mark.into())
            .collect()
    }

    fn clear_marks(&mut self) {
        self.buffer.marks.clear();
    }
}

impl buffer::PreviewDemand for SourceView {
    fn preview_runtime(&self) -> &crate::mode::runtime::Runtime {
        &self.buffer.runtime
    }
}

impl buffer::Highlighting for SourceView {
    fn pause_highlighting(&mut self) {
        self.suspend_highlighting();
    }

    fn restart_highlighting(&mut self) {
        self.resume_highlighting();
    }
}

#[cfg(test)]
mod scroll_harness;

/// The symbol row is also the tree search's text, including uncached entries.
fn write_source_tree_row(text: &mut String, symbol: &Symbol, folded: bool, styled: bool) {
    use std::fmt::Write;
    let (line_style, symbol_style, reset) = if styled {
        (faces::SEARCH_LINE.ansi, SYMBOL_STYLE.ansi, "\x1b[0m")
    } else {
        ("", "", "")
    };
    let indentation = "                                                ";
    text.clear();
    write!(
        text,
        "{line_style}{:>5}{reset}  {}{symbol_style}{}",
        symbol.line,
        &indentation[..2 * symbol.depth.min(24)],
        if folded { "▸ " } else { "" },
    )
    .unwrap();
    if styled {
        super::outline_tree::write_label(symbol, false, text);
    } else {
        text.push_str(&symbol.label);
    }
    text.push_str(reset);
}

impl super::outline_tree::OutlineLabel for Symbol {
    fn label(&self, qualified: bool) -> &str {
        if qualified {
            &self.qualified
        } else {
            &self.label
        }
    }
    fn label_spans(&self, qualified: bool) -> &[pere_syntax::outline::LabelSpan] {
        if qualified {
            &self.qualified_spans
        } else {
            &self.label_spans
        }
    }
    fn is_preamble(&self) -> bool {
        self.preamble
    }
}

struct SourceTreeEntries<'a> {
    projection: &'a super::outline_tree::TreeProjection,
    symbols: &'a Vec<Symbol>,
    lines: &'a [String],
    labels: &'a [String],
    ready: bool,
    folded: &'a Folds<SourceFoldKey>,
}
impl OutlineFoldEntries for Vec<Symbol> {
    type Key = SourceFoldKey;
    fn fold_key(&self, entry: usize) -> Self::Key {
        fold_key(&self[entry])
    }
    fn foldable(&self, entry: usize) -> bool {
        self[entry].end_line > self[entry].line
    }
}

impl OutlineLevels for SourceTreeEntries<'_> {
    fn entry_count(&self) -> usize {
        self.projection.count(self.symbols.len())
    }
    fn entry_level(&self, entry: usize) -> usize {
        self.projection.node(entry).map_or_else(
            || self.symbols[0].depth,
            |node| self.symbols.entry_level(node),
        )
    }
}
impl TreeEntries for SourceTreeEntries<'_> {
    fn source_anchor(&self, entry: usize) -> Option<usize> {
        self.projection
            .node(entry)
            .map_or(Some(1), |node| self.symbols.source_anchor(node))
    }
    fn styled_row(&self, entry: usize) -> &str {
        let folded = self
            .projection
            .node(entry)
            .is_some_and(|node| self.folded.contains(&fold_key(&self.symbols[node])));
        &self.lines[entry * 2 + usize::from(folded)]
    }
    fn search_ready(&self) -> bool {
        self.ready
    }
    fn label_parts(&self, entry: usize) -> Option<super::outline_tree::TreeLabelParts<'_>> {
        let node = self.projection.node(entry)?;
        let symbol = &self.symbols[node];
        let text = self.labels.get(node)?.as_str();
        let folded = !symbol.preamble && self.folded.contains(&fold_key(symbol));
        Some(super::outline_tree::TreeLabelParts {
            text,
            insertion: text.len() - symbol.label.len(),
            decoration: if folded { "▸ " } else { "" },
        })
    }
}

/// The byte offset in `line` of its `chars`th character, counting each
/// invalid UTF-8 run as one character as lossy decoding shows it; the
/// line's length when it is shorter.
fn char_offset(line: &[u8], mut chars: usize) -> usize {
    let mut offset = 0;
    for chunk in line.utf8_chunks() {
        for (byte, _) in chunk.valid().char_indices() {
            if chars == 0 {
                return offset + byte;
            }
            chars -= 1;
        }
        offset += chunk.valid().len();
        if !chunk.invalid().is_empty() {
            if chars == 0 {
                return offset;
            }
            chars -= 1;
            offset += chunk.invalid().len();
        }
    }
    offset
}

/// What `M-.` needs from the source view: where point is and the text
/// around it.
pub(super) struct XrefContext {
    pub(super) path: PathBuf,
    pub(super) line: usize,
    /// Point's 1-based character column, when known.
    pub(super) column: Option<usize>,
    /// Point's line, made safe for display.
    pub(super) text: String,
    pub(super) source: std::sync::Arc<crate::resource::ResourceBytes>,
    pub(super) point_byte: Option<usize>,
}

#[cfg(test)]
mod cache_tests;
#[cfg(test)]
mod embedded_tests;
#[cfg(test)]
mod wake_tests;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod preparation_diagnostic_tests;

impl super::keymap::registry::Registry {
    /// Open `link` in the major mode the loader picks for it.
    #[cfg(test)]
    pub(super) fn open_source(
        self: &Arc<Self>,
        link: &FileLink,
        width: usize,
        height: usize,
    ) -> io::Result<SourceView> {
        let envelope = self.load_resource_envelope(link, None, width)?;
        SourceView::from_envelope(link, envelope, width, height, &self.modes)
    }

    /// Open `link` as a buffer in `major_mode`.
    pub(super) fn open_source_in_mode(
        self: &Arc<Self>,
        link: &FileLink,
        major_mode: &'static MajorMode,
        width: usize,
        height: usize,
    ) -> io::Result<SourceView> {
        self.open_source_in_window(link, major_mode, width, height, None)
    }

    /// Open a provider for a window's geometry and optional picker panel.
    /// Configure the initial demand before any highlight worker starts.
    pub(super) fn open_source_in_window(
        self: &Arc<Self>,
        link: &FileLink,
        major_mode: &'static MajorMode,
        width: usize,
        height: usize,
        picker: Option<buffer::PickerRows>,
    ) -> io::Result<SourceView> {
        let (resource, styled) = self.load_buffer_resource(link, major_mode, width)?;
        SourceView::from_loaded_resource(
            link,
            major_mode,
            width,
            height,
            picker,
            resource,
            styled.map(Arc::new),
            SourceRuntime::Create(&self.modes),
        )
    }
}

/// A source view's interpretation authority: one already prepared by its
/// caller, or a new one under the session catalog.
enum SourceRuntime<'a> {
    Prepared(
        crate::mode::runtime::Runtime,
        crate::mode::runtime::Diagnostics,
    ),
    Create(&'a Arc<pere_core::mode::Catalog>),
}

#[cfg(test)]
impl SourceView {
    pub(super) fn open(link: &FileLink, width: usize, height: usize) -> io::Result<Self> {
        Arc::new(super::keymap::registry::Registry::default()).open_source(link, width, height)
    }
    pub(super) fn open_in_mode(
        link: &FileLink,
        mode: &'static MajorMode,
        width: usize,
        height: usize,
    ) -> io::Result<Self> {
        Arc::new(super::keymap::registry::Registry::default())
            .open_source_in_mode(link, mode, width, height)
    }
    pub(super) fn open_in_window(
        link: &FileLink,
        mode: &'static MajorMode,
        width: usize,
        height: usize,
        picker: Option<buffer::PickerRows>,
    ) -> io::Result<Self> {
        Arc::new(super::keymap::registry::Registry::default())
            .open_source_in_window(link, mode, width, height, picker)
    }
}

impl buffer::CommandEffects for SourceView {
    #[cfg(all(feature = "ext", test))]
    fn command_fold_keys(&self) -> Vec<usize> {
        let mut keys: Vec<_> = self
            .folded
            .keys()
            .flat_map(|key| fold_symbols(&self.buffer.outline, *key).map(|(index, _)| index))
            .collect();
        keys.sort_unstable();
        keys
    }
    #[cfg(feature = "ext")]
    fn command_outline_generation(&self) -> u64 {
        self.outline_generation
    }
    #[cfg(feature = "ext")]
    fn command_witness(
        &self,
        buffer: super::buffer_store::BufferId,
    ) -> Option<super::cell_map::Witness> {
        Some(self.position_witness(buffer, self.frame_layout()))
    }
    fn command_source(&self) -> Option<(&str, usize, bool)> {
        let point = self.source_point()?;
        Some((
            self.buffer.resource.text().ok()?,
            point.byte(),
            point.affinity() == crate::document::Affinity::After,
        ))
    }
    fn command_accepts_byte(&self, byte: usize) -> bool {
        crate::position::LiteralPosition::new(
            &self.buffer.resource,
            byte,
            crate::document::Affinity::Before,
        )
        .is_some()
    }
    #[cfg(feature = "ext")]
    fn command_input(
        &self,
        ticket: u64,
        prefix: i32,
    ) -> Result<buffer::CommandInput, &'static str> {
        use crate::ext::command::{NODE_LIMIT, Node, Snapshot, TEXT_LIMIT};
        if self.buffer.source.len() > TEXT_LIMIT || self.buffer.outline.len() > NODE_LIMIT {
            return Err("Extension command snapshot exceeds its bound");
        }
        if !self.outline_ready {
            return Err("Extension command outline is not ready");
        }
        let point = self
            .source_point()
            .ok_or("No source point for extension command")?;
        let byte = point.byte() as u32;
        let after = point.affinity() == crate::document::Affinity::After;
        let source = self.buffer.resource.clone();
        let outline = self.buffer.outline.clone();
        let starts = self.buffer.line_starts.clone();
        let generation = self.outline_generation;
        Ok(Box::new(move |permit| {
            permit.check()?;
            let mut nodes = Vec::new();
            nodes
                .try_reserve_exact(outline.len())
                .map_err(|_| "Outline snapshot allocation refused")?;
            for item in outline.iter() {
                permit.check()?;
                nodes.push(Node {
                    start: starts
                        .get(item.line.saturating_sub(1))
                        .copied()
                        .unwrap_or(0) as u32,
                    end: starts
                        .get(item.end_line)
                        .copied()
                        .unwrap_or(source.bytes.len()) as u32,
                    depth: item.depth as u32,
                });
            }
            let snapshot = Snapshot {
                window: ticket,
                buffer: ticket,
                generation: ticket,
                outline_generation: generation,
                byte,
                after,
                prefix,
                text: Vec::new(),
                nodes,
            };
            snapshot.with_text(&source.bytes)
        }))
    }
    fn command_mark(&self) -> Option<super::Mark> {
        Some(self.current_mark().into())
    }
    fn command_push_mark(&mut self, mark: super::Mark) {
        let saved = SourceMark {
            exact: mark
                .exact
                .as_ref()
                .and_then(crate::position::SnapshotPosition::literal)
                .cloned(),
            line: mark.source_line,
            column: mark.source_column,
            screen_offset: mark.screen_offset,
        };
        self.push_mark(saved);
    }
    fn command_move(&mut self, byte: usize, after: bool) {
        let affinity = if after {
            crate::document::Affinity::After
        } else {
            crate::document::Affinity::Before
        };
        let Some(exact) =
            crate::position::LiteralPosition::new(&self.buffer.resource, byte, affinity)
        else {
            return;
        };
        let Some((line, column)) = self.buffer.resource.line_column(byte) else {
            return;
        };
        self.restore_external_mark(SourceMark {
            exact: Some(exact),
            line,
            column,
            screen_offset: self.visible_row().saturating_sub(self.top),
        });
    }
    fn command_folds(&mut self, assignments: &[pere_core::command_effect::FoldAssignment]) {
        self.absolute_folds(
            assignments
                .iter()
                .map(|assignment| (assignment.node as usize, assignment.folded)),
        );
    }
}
