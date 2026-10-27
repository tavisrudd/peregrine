use super::async_open::{WorkerJob, WorkerPermit};
mod highlight;
pub(crate) use highlight::highlight_excerpt;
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
use super::faces::{self, FaceId, SyntaxColours};
use super::frame_state::{SOURCE_DEMAND_DIRTY, SOURCE_RESULTS_DIRTY};
use super::header_line::{HeaderAnchor, HeaderLine, HeaderOutline, HeaderVisibility, WithHeader};
use super::message_log::{Echo, EchoKind};
use super::motion::{
    half_page, scroll_key_move, MotionOptions, Move, Moved, OutlineLevels, OutlineMotion,
    PointMotion, RecenterCycle, WindowRows,
};
use super::narrowing::Narrowing;
use super::outline_tree::{
    Companion, TreeEntries, TreeRows, TreeSearch as SourceTreeSearch, TreeViewport, TreeWindow,
};
use super::search_ui::{
    draw_line_result_occurrence, draw_query_prompt, draw_result, line_indicator, match_patch,
    selection_counter, wheel_direction, SearchSelection,
};
pub(super) use super::search_ui::{edit_query, QueryEdit};
use super::window::{FrameLayout, MouseTarget};
use super::{
    first_visible_match, search_line_in_bytes, CurrentLine, CurrentLineHighlight,
    CurrentLineOptions, FileLink, FileMark, LineContext, LinkHit, Orderless, SEARCH_PROMPT_STYLE,
};
#[cfg(test)]
use crate::mode::mode_for;
use crate::mode::MajorMode;
use crate::source_outline::{self, Symbol};
use crossterm::event::KeyEvent;
use crossterm::event::{
    Event, KeyCode, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use interpretation::SourceInterpretation;
use projection::{LiteralProjection, ProjectionColumns, ProjectionLines, ProjectionLinks};
#[cfg(test)]
use std::fs;
use std::{
    collections::{HashMap, HashSet},
    io,
    ops::Range,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc, Arc,
    },
    thread,
    time::{Duration, Instant},
};
use typed_syntax::{SyntaxChunk, SyntaxRow};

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
        folded: &HashSet<usize>,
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
        folded: &HashSet<usize>,
        zoom: Option<(usize, usize)>,
    ) -> Self {
        let (start, end) = zoom.map_or((1, total), |(start, end)| (start, end.min(total)));
        if start > end {
            return Self::default();
        }
        let mut hidden: Vec<_> = folded
            .iter()
            .filter_map(|index| outline.get(*index))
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
        self.projected.get(row).map_or(0, |(_, part)| *part)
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
    undo: super::fold_state::FoldUndo<()>,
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
    std::iter::from_fn(move || loop {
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
    })
}

fn advance_glyph(column: usize, glyph: &str) -> usize {
    if glyph == "\t" {
        column + 8 - column % 8
    } else {
        column + crate::render::visible_width(glyph)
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
fn next_bare_url(raw: &str, from: usize) -> Option<(usize, usize)> {
    let mut at = from;
    while let Some(relative) = raw[at..].find("http") {
        let start = at + relative;
        let glued = raw[..start]
            .chars()
            .next_back()
            .is_some_and(char::is_alphanumeric);
        if !glued {
            if let Some(len) = crate::render::bare_url_len(&raw[start..]) {
                return Some((start, start + len));
            }
        }
        at = start + 4;
    }
    None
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
        syntax: Option<&dyn crate::mode::CommentLinks>,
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
        Self::parse_with_syntax(raw, origin, Some(&crate::mode::CommonCommentLinks))
    }

    fn parse_with_syntax(
        raw: &str,
        origin: usize,
        syntax: Option<&dyn crate::mode::CommentLinks>,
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
        loop {
            let bracket = brackets.then(|| raw[cursor..].find("[[")).flatten();
            let bare = next_bare_url(raw, cursor);
            let (start, end, shown, target) = match (bracket.map(|at| cursor + at), bare) {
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
    highlight: &'static dyn crate::mode::Highlight,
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
            crate::wake::result_ready();
        }
    }
}

/// Start the highlight worker thread. It holds `token` until it exits.
#[cfg(test)]
fn spawn_highlight_worker(
    setup: WorkerSetup,
    requests: mpsc::Receiver<WorkerInput>,
    results: crate::worker::UiSender<HighlightResult>,
    token: Arc<()>,
) -> io::Result<()> {
    let context = crate::event_trace::current();
    let notification =
        crate::wake::NotificationContext::capture().for_worker(crate::wake::SOURCE_RESULTS);
    thread::Builder::new()
        .name("ov-highlight-source".to_owned())
        .spawn(move || {
            let _token = token;
            let _notification = notification.install();
            highlight_worker(setup, requests, results, context);
        })
        .map(drop)
}

fn spawn_highlight_worker_recording(
    setup: WorkerSetup,
    requests: mpsc::Receiver<WorkerInput>,
    results: crate::worker::UiSender<service::SourcePublication>,
    token: Arc<()>,
    publications: Option<Arc<AtomicU64>>,
) -> io::Result<()> {
    let context = crate::event_trace::current();
    let notification =
        crate::wake::NotificationContext::capture().for_worker(crate::wake::SOURCE_RESULTS);
    thread::Builder::new()
        .name("ov-highlight-source".to_owned())
        .spawn(move || {
            let mut notification = notification.install();
            let _token = token;
            let _completion = SourcePublicationEnd(publications.clone());
            let mut wake = crate::wake::result_ready;
            // The publisher owns the sender, so it closes before the outer
            // terminal guard commits, on both normal return and unwind.
            highlight_worker_publishing(
                setup,
                requests,
                context,
                &mut notification,
                move |result, requested| {
                    publish_highlight_result_recorded(
                        &results,
                        result,
                        requested,
                        &mut wake,
                        publications.as_deref(),
                    )
                },
            );
        })
        .map(drop)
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
        let theme = highlight::theme(syntax.theme);
        match self {
            // New colours over the same parse: every checkpoint stays.
            Self::Syntect(active) => active.retheme(theme),
            Self::Tree(active) => active.retheme(theme, syntax.faces),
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
fn whole_parse(setup: &WorkerSetup) -> Option<&'static crate::ts_highlight::TreeSitterColour> {
    if setup.delta_rows.is_some() || setup.source.len() > highlight::WHOLE_PARSE_BYTES {
        return None;
    }
    setup.highlight.tree_sitter()
}

/// The syntax colours a source in `highlight`'s mode shows: the active
/// theme's, with its syntax faces only for a mode that colours by capture.
fn syntax_colours(highlight: &dyn crate::mode::Highlight) -> SyntaxColours {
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
                highlight::theme(syntax.theme),
                syntax.faces,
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
                "ov.syntax.chunk",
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

fn prepare_outline(
    mut symbols: Vec<Symbol>,
    total: usize,
    mode: &'static crate::mode::MajorMode,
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
    pub(in crate::tui) folded: HashSet<usize>,
    fold_snapshot: HashSet<usize>,
    fold_generation: u64,
    publish_folds: bool,
    pub(in crate::tui) resume_origin: Option<super::entry_view::Retired<Box<reload::ResumeState>>>,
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
    projection_job: Option<WorkerJob<super::entry_view::Retired<projection::Reflow>>>,
    projection_recovery_window: Option<std::ops::Range<usize>>,
    /// A failed request stays windowed until its geometry or policy changes.
    projection_failed: bool,
    projection_request_width: usize,
    projection_request_policy: Option<(bool, super::line_layout::WrapOptions)>,
    /// Lines of the adopted projection when it is a partial window, laid
    /// out around the viewport while the complete projection is prepared.
    projection_window: Option<std::ops::Range<usize>>,
    picker: Option<SymbolPicker>,
    tree: Companion,
    /// The tree companion's width as the window's divider drag left it.
    tree_share: Option<super::window::TreeShare>,
    tree_lines: TreeRows,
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

impl WithHeader for SourceView {
    fn header_line(&mut self) -> &mut HeaderLine {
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

    fn header_anchor_offset(&self, anchor: HeaderAnchor) -> Option<usize> {
        let line = match anchor {
            HeaderAnchor::WindowStart if !self.tree_only() => self.visible.line_at(self.top)?,
            _ => self.point,
        };
        self.buffer.line_starts.get(line.checked_sub(1)?).copied()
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

    fn header_entry(&self, anchor: HeaderAnchor) -> Option<usize> {
        let line = match anchor {
            HeaderAnchor::WindowStart if !self.tree_only() => {
                self.visible.line_at(self.top).unwrap_or(self.point)
            }
            _ => self.point,
        };
        self.symbol_index_at(line)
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

    fn initial_headerless_end(&self) -> Option<usize> {
        // A narrowed window starts at its own symbol's opening line.
        let first = match self.zoom_extent() {
            Some((line, _)) => Some(line),
            None => self
                .buffer
                .outline
                .iter()
                .find(|entry| !entry.preamble)
                .map(|entry| entry.line),
        };
        Some(
            first
                .and_then(|line| self.visible.row_of(line))
                .map_or(usize::MAX, |row| row + 1),
        )
    }

    fn entry_segment(&self, entry: usize, label: &mut String) -> (usize, usize) {
        let symbol = &self.buffer.outline[entry];
        label.push_str(&symbol.label);
        (symbol.line, symbol.depth + 1)
    }
}

impl SourceView {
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
            self.tree.search = None;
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
        self.tree.search = search;
    }
    fn take_tree_search(&mut self) -> Option<SourceTreeSearch> {
        self.tree.search.take()
    }

    pub(super) fn mark_key(&self) -> (PathBuf, Option<String>) {
        (
            self.buffer.path.clone(),
            self.buffer.resource.revision.clone(),
        )
    }

    /// The file's modification time when this view read it.
    pub(super) fn modified(&self) -> Option<std::time::SystemTime> {
        self.buffer.resource.modified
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
            (self.outline_ready && self.buffer.outline.is_empty())
                .then_some("No outline for this file")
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
        let mut folded: Vec<_> = self.folded.iter().copied().collect();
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
        assert!(self.outline_ready && !self.waiting() && self.first_viewport_ready(),
            "source frame fixture: outline={} waiting={} viewport_ready={} projection_pending={} full_pending={} backlog={} paint={} projection={}",
            self.outline_ready, self.waiting(), self.first_viewport_ready(), self.projection_job.is_some(), self.full_pending, self.results_backlog, self.paint_revision, self.projection_generation);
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

    /// Open `link` in the major mode the loader picks for it.
    pub(super) fn open(link: &FileLink, width: usize, height: usize) -> io::Result<Self> {
        let envelope = super::load_resource_envelope(link, None, width)?;
        Self::from_envelope(link, envelope, width, height)
    }

    pub(super) fn from_envelope(
        link: &FileLink,
        envelope: crate::loading::Envelope,
        width: usize,
        height: usize,
    ) -> io::Result<Self> {
        Self::from_loaded_resource(
            link,
            envelope.mode,
            width,
            height,
            None,
            envelope.resource,
            envelope.styled.map(Arc::new),
            None,
        )
    }

    /// Open `link` as a buffer in `major_mode`.
    pub(super) fn open_in_mode(
        link: &FileLink,
        major_mode: &'static MajorMode,
        width: usize,
        height: usize,
    ) -> io::Result<Self> {
        Self::open_in_window(link, major_mode, width, height, None)
    }

    /// Open a provider for a window's geometry and optional picker panel.
    /// Configure the initial demand before any highlight worker starts.
    pub(super) fn open_in_window(
        link: &FileLink,
        major_mode: &'static MajorMode,
        width: usize,
        height: usize,
        picker: Option<buffer::PickerRows>,
    ) -> io::Result<Self> {
        let (resource, styled) = super::load_buffer_resource(link, major_mode, width)?;
        Self::from_loaded_resource(
            link,
            major_mode,
            width,
            height,
            picker,
            resource,
            styled.map(Arc::new),
            None,
        )
    }

    pub(super) fn from_resource(
        link: &FileLink,
        major_mode: &'static MajorMode,
        width: usize,
        height: usize,
        picker: Option<buffer::PickerRows>,
        resource: Arc<crate::resource::ResourceData>,
    ) -> io::Result<Self> {
        if resource.revision != link.revision {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "resource revision does not match source view",
            ));
        }
        Self::from_loaded_resource(
            link, major_mode, width, height, picker, resource, None, None,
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
            Some((runtime, diagnostics)),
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
        existing_runtime: Option<(
            crate::mode::runtime::Runtime,
            crate::mode::runtime::Diagnostics,
        )>,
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
                    let symbols = source_outline::parse(major_mode, &bytes);
                    let resolved = source_outline::resolve_target(&symbols, search);
                    initial_outline = Some(symbols);
                    resolved.and_then(|line| {
                        line.ok_or_else(|| format!("source symbol {search:?} not found"))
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
        let modified_label = modified
            .map(|modified| super::format_modified_label(modified.into(), chrono::Local::now()));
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
        let (runtime, diagnostics) = match existing_runtime {
            Some(prepared) => prepared,
            None => {
                let runtime = major_mode.create_runtime(&link.path);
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
            visibility: visibility::SourceVisibility::new(),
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
            folded: HashSet::new(),
            fold_snapshot: HashSet::new(),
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
            visible: VisibleLines::rebuild(total, &[], &HashSet::new(), None),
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
            projection_failed: false,
            projection_request_width: usize::MAX,
            projection_request_policy: None,
            projection_window: None,
            picker: None,
            tree: Companion::new(0),
            tree_share: None,
            tree_lines: TreeRows::default(),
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
            if let Err(error) = view.wait_for_first_viewport(permit) {
                if permit.cancelled() {
                    return Err(error);
                }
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
    ) -> impl FnOnce(usize, usize) -> Self + Send + 'static {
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
        let inputs = self.layout_inputs(request);
        self.layout_cache.get(inputs.into(), || {
            super::window::ResponsivePolicy::resolve(request)
                .with_initial_header(self.initial_headerless_end(), self.top)
                .with_pending_header(inputs.pending)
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
            theme: super::faces::generation(),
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
                    .map_or(text, |text| text.strip_suffix("\r").unwrap_or(text));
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
        {
            if let Some(previous) = self.source_point() {
                if let Some(column) = count_from(previous.byte(), column) {
                    return Some(column);
                }
            }
        }
        let start = *self.buffer.line_starts.get(line.checked_sub(1)?)?;
        if Arc::ptr_eq(&self.buffer.source, &self.buffer.resource.bytes) {
            if let Some((base, column)) = self.literal_lines.get(line - 1).and_then(|literal| {
                let part = literal.row_for_raw_byte(byte.checked_sub(start)?, affinity)?;
                let column = *self.literal_columns.get(line - 1)?.get(part)?;
                let run = literal.rows.get(part)?.positions.iter().find(|run| {
                    run.kind != crate::render::provenance::Kind::Hidden && !run.rendered.is_empty()
                })?;
                Some((start + run.source.start, column))
            }) {
                if let Some(column) = count_from(base, column) {
                    return Some(column);
                }
            }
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
        }) {
            if let Some(direction) = wheel_direction(mouse.kind) {
                self.scroll(direction);
            }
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
                .map_or(0, |(_, part)| part)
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
            .map_or(0, |columns| {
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
        if self.projection_width == width && same_policy && self.projection_window.is_none() {
            self.projection_job = None;
            self.projection_recovery_window = None;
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
        let first = self.frame_layout().content_top(self.top);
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
        let Some((wrapped, options)) = self.projection_request_policy else {
            return false;
        };
        let Some(lines) = self.viewport_lines() else {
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
            ..(lines.end + margin).min(starts.partition_point(|start| *start <= high));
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
        if self.projection_job.is_some()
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
        self.projection_job = Some(WorkerJob::spawn_waking("Source reflow", move |permit| {
            permit.check()?;
            let (folds, folded) = match local_folds {
                Some(local) => local,
                None => visibility.snapshot(permit)?,
            };
            let prepared = LiteralProjection::prepare_window(
                &source, &raw, width, wrapped, options, syntax, &starts, window,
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
            Ok(super::entry_view::Retired::new(projection::Reflow {
                projection: Arc::new(prepared),
                window: Some(projection::WindowAdoption {
                    rows: super::entry_view::Retired::new(rows),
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
        metadata: Option<super::entry_view::Retired<projection::WindowRows>>,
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
        if prepared.complete() {
            self.projection_failed = false;
        }
        self.projection_width = prepared.width;
        self.projection_wrapped = prepared.wrapped;
        self.projection_options = prepared.options;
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
            drop(super::entry_view::Retired::new((previous, old_counts)));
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
        self.sync_point_part();
        let (_, top) = layout.rows(|mark| self.row_for_source_mark(mark), 0, self.visible_row());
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
        self.synchronize_folds();
        self.fold_markers = self
            .folded
            .iter()
            .filter_map(|index| self.buffer.outline.get(*index).map(|symbol| symbol.line))
            .collect();
        self.visible = VisibleLines::rebuild_within(
            self.buffer.total,
            self.buffer.outline.as_ref(),
            &self.folded,
            self.zoom_extent(),
        );
        if self.projection_wrapped && !self.literal_lines.is_empty() {
            self.visible.project_counts(&self.projection_counts);
        }
        self.point = self.visible.nearest(self.point).unwrap_or(1);
        self.top = self
            .visible_row()
            .saturating_sub(screen_offset)
            .min(self.max_top());
        self.tree_projection_dirty = true;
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
                self.folded.contains(&node)
            });
        self.tree_levels.clear();
        for entry in 0..self.tree_projection.count(self.buffer.outline.len()) {
            self.tree_levels
                .push(self.tree_projection.node(entry).map_or_else(
                    || self.buffer.outline.first().map_or(0, |symbol| symbol.depth),
                    |node| self.buffer.outline[node].depth,
                ));
        }
        self.tree.range_end = self.tree_levels.len();
        self.tree.cursor = selected.map_or(0, |node| self.tree_projection.entry(node));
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
        if let Some((start, end)) = self.zoom_extent() {
            if line < start || line > end {
                self.zoom = None;
                self.zoom_pending = None;
            }
        }
        let before = self.folded.clone();
        self.folded.retain(|index| {
            self.buffer
                .outline
                .get(*index)
                .is_none_or(|symbol| line <= symbol.line || line > symbol.end_line)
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
        super::cursor_dispatch::capture_projection(self);
        let Some(symbol) = self.buffer.outline.get(index) else {
            return;
        };
        if symbol.end_line <= symbol.line {
            return;
        }
        let heading = symbol.line;
        let should_fold = fold.unwrap_or(!self.folded.contains(&index));
        if should_fold == self.folded.contains(&index) {
            return;
        }
        let screen_offset = self.visible_row().saturating_sub(self.top);
        if should_fold {
            self.folded.insert(index);
            if self.point > heading && self.point <= symbol.end_line {
                self.point = heading;
            }
        } else {
            self.folded.remove(&index);
        }
        self.rebuild_visibility(screen_offset);
    }

    #[cfg(test)]
    pub(in crate::tui) fn set_fold_for_test(&mut self, index: usize, folded: bool) {
        self.set_fold(index, Some(folded));
    }

    pub(super) fn fold_depth(&mut self, command: super::keymap::Command) {
        let range = self.entry_range();
        let top = range
            .clone()
            .map(|node| self.buffer.outline[node].depth)
            .min()
            .unwrap_or(0);
        let headings: Vec<_> = range
            .clone()
            .map(|node| (node, self.buffer.outline[node].depth - top + 1))
            .collect();
        let mut current = crate::folds::Folds::new();
        for node in &self.folded {
            if range.contains(node) {
                current.insert(*node);
            }
        }
        let folds = super::outline_tree::fold_depth_plan(&headings, &current, command);
        self.folded.retain(|node| !range.contains(node));
        self.folded.extend(folds.iter().filter_map(|(node, _)| {
            (self.buffer.outline[node].end_line > self.buffer.outline[node].line).then_some(node)
        }));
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
        let applicable = super::outline_tree::fold_children(
            self.buffer.outline.as_ref(),
            index,
            fold,
            |index| scope.contains(&index),
            |index, fold| {
                changed |= if fold {
                    self.folded.insert(index)
                } else {
                    self.folded.remove(&index)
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
                .iter()
                .map(|index| &self.buffer.outline[*index])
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
        self.folded.retain(|folded| {
            self.buffer
                .outline
                .get(*folded)
                .is_none_or(|symbol| line <= symbol.line || line > symbol.end_line)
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
        self.refresh_tree_search_matches(true, None)
            .expect("interactive tree search cannot be cancelled");
    }

    fn refresh_tree_search_matches(
        &mut self,
        preview: bool,
        permit: Option<&super::async_open::WorkerPermit>,
    ) -> Result<(), String> {
        let Some(search) = self.tree_search() else {
            return Ok(());
        };
        let origin = search.origin_cursor;
        let range = 0..self.tree_levels.len();
        let Some(search) = &mut self.tree.search else {
            return Ok(());
        };
        let entries = SourceTreeEntries {
            symbols: self.buffer.outline.as_ref(),
            projection: &self.tree_projection,
            lines: &self.tree_lines,
            folded: &self.folded,
        };
        if let Some(permit) = permit {
            search.refresh_checked(&entries, range, origin, true, || permit.check())?;
        } else {
            search.refresh(&entries, range, origin, true);
        }
        if preview {
            if let Some(&index) = search.matches.get(search.selected) {
                self.select_tree_match(index);
            }
        }
        Ok(())
    }

    fn step_tree_search(&mut self, amount: isize, wrap: bool) {
        if let Some(search) = self.tree_search_mut() {
            if search.step(amount, wrap) {
                let index = search.matches[search.selected];
                self.select_tree_match(index);
            }
        }
    }

    fn tree_search_endpoint(&mut self, last: bool) {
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
        if self.buffer.marks.last() != Some(mark.clone()) {
            self.buffer.marks.push(mark);
            if self.buffer.marks.len() > 64 {
                self.buffer.marks.remove(0);
            }
        }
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

    pub(super) fn link_flash_deadline(&self) -> Option<Instant> {
        self.link_flash
            .as_ref()
            .map(super::LinkPulse::next_deadline)
    }

    pub(super) fn hovering_link(&self) -> bool {
        self.hovered_link.is_some() || self.header.hover().is_some()
    }

    pub(super) fn expire_link_flash(&mut self, now: Instant) -> bool {
        super::pulse::tick(&mut self.link_flash, now)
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
            drop(super::entry_view::Retired::new(old));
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
        drop(super::entry_view::Retired::new(old));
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
                    if let Some(reveal) = publication.reveal {
                        if !self.install_search_reveal(reveal) {
                            self.refresh_search();
                            continue;
                        }
                    }
                    if let Some(restore) = restore {
                        let old_undo = self
                            .search_mut()
                            .map(|search| std::mem::take(&mut search.layout.undo));
                        drop(super::entry_view::Retired::new(old_undo));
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
                        drop(super::entry_view::Retired::new(old));
                        search.rebase_if_wrapped();
                    } else {
                        self.search_mut().unwrap().session.selected_anchors = publication.anchors;
                    }
                    if let Some(selected) = publication.selected {
                        if let Some(crate::position::SnapshotPosition::Literal(position)) = self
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
                drop(super::entry_view::Retired::new(search));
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
                drop(super::entry_view::Retired::new(search));
            }
            A::Direction(direction) => self.switch_search_direction(direction < 0),
            A::Endpoint(last) => self.select_search_endpoint(last),
            A::Step { amount, wrap } => self.step_search(amount, wrap),
            A::Page(amount) => self.step_search(amount, false),
            A::Complete => self.complete_selected_search_word(),
            A::Edit => {
                if let Some(key) = key {
                    if self.search_mut().unwrap().edit(key) == QueryEdit::Changed {
                        self.refresh_search();
                    }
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
            A::Accept => self.set_tree_search(None),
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
                if let Some(key) = key {
                    if let Some(search) = self.tree_search_mut() {
                        if edit_query(&mut search.query, &mut search.input_cursor, key)
                            == QueryEdit::Changed
                        {
                            self.refresh_tree_search();
                        }
                    }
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
                if let Some(message) = self.tree_unavailable_message() {
                    self.echo_message = Some(message.to_owned().into());
                    return true;
                }
                return super::window::companion_command(self, command);
            }
            C::CancelTree | C::AcceptTree | C::SelectAndHideTree | C::HideTree => {
                return super::window::companion_command(self, command)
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
                .map_or(0, |search| search.occurrences.occurrences.len()),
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

    /// The symbols the background parse found, in place.
    fn install_outline(&mut self, outline: PreparedOutline) {
        // The resolved outline can give the window a header row it did not
        // have while the outline was pending.
        let before = self.window_rows();
        self.buffer.outline = outline.symbols;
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

    /// Install highlighted rows for `chunk`: only the `visible` offsets, or
    /// every row. With `reset`, rows outside `visible` stop counting as
    /// ready, because they were approximate.
    fn store_chunk_rows(
        &mut self,
        chunk: usize,
        visible: Option<Vec<usize>>,
        rows: Arc<Vec<String>>,
        typed: Option<Arc<SyntaxChunk>>,
        reset: bool,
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
            let complete = self.cache.contains_key(&chunk) && !self.partial.contains_key(&chunk);
            let ready = self.partial.entry(chunk).or_insert([complete; CHUNK]);
            if reset {
                *ready = [false; CHUNK];
            }
            let cached = self
                .cache
                .entry(chunk)
                .or_insert_with(|| Arc::new(vec![String::new(); rows.len()]));
            let cached = Arc::make_mut(cached);
            for (index, row) in rows.iter().enumerate() {
                if offsets.binary_search(&index).is_ok() {
                    cached[index] = row.clone();
                    ready[index] = true;
                }
            }
        } else {
            self.cache.insert(chunk, rows);
            self.partial.remove(&chunk);
        }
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
        if collect && !self.outline_ready {
            if let Some(outline) = self.request.outline() {
                self.adopt_outline(outline);
                changed = true;
            }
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
                        self.store_chunk_rows(chunk, visible, rows, typed, false);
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
                    self.store_chunk_rows(chunk, visible, rows, typed, was_approximate);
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
        self.search_work_pending()
            || self.projection_job.is_some()
            || self.literal_style_job.is_some()
            || !self.pending.is_empty()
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
        if let Event::Key(key) = input {
            if self.search().is_none()
                && self.picker.is_none()
                && super::window::companion_key(self, key)
            {
                self.request_visible();
                return false;
            }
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
        if let Event::Mouse(mouse) = input {
            if let Some((layout, target)) = presented_mouse {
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
                        if mouse.kind == MouseEventKind::Down(MouseButton::Left) {
                            if let Some(hit) = self.link_hit_at(mouse) {
                                self.pending_link = Some((
                                    hit.target.clone(),
                                    mouse.modifiers.contains(KeyModifiers::ALT),
                                ));
                                return false;
                            }
                        }
                    }
                    self.handle_picker_mouse(mouse, layout, target);
                    return false;
                }
            }
        }
        if let Event::Mouse(mouse) = &input {
            if let Some((layout, target)) = presented_mouse.filter(|_| !self.tree_only()) {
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
                if mouse.kind == MouseEventKind::Down(MouseButton::Left) {
                    if let Some(hit) = link_mouse.and_then(|mouse| self.link_hit_at(mouse)) {
                        self.pending_link = Some((
                            hit.target.clone(),
                            mouse.modifiers.contains(KeyModifiers::ALT),
                        ));
                        return false;
                    }
                }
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
                            mouse.row as usize,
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
                                    + self.literal_lines.get(line - 1).map_or(0, |literal| {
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
                draw_query_prompt(
                    &mut canvas.region(layout.panel.prompt),
                    0,
                    &prompt,
                    &search.query,
                    search.input_cursor,
                    layout.panel.prompt.width,
                );
            }
            self.draw_footer(canvas, layout.rects.modeline);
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
                let text_width = if truncated {
                    width.saturating_sub(2)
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
                let folded = self.fold_markers.contains(&line_number);
                let row_width = if folded {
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
                            ) {
                                if count > 0 {
                                    let paints = &search.occurrences.paint_spans
                                        [first.paint_start..last.paint_end];
                                    super::search_ui::patch_byte_spans(
                                        canvas, screen_row, paints, 0, None, false,
                                    );
                                }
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
                                at.saturating_sub(literal.map_or(0, |row| row.characters.start))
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
                        .map_or(raw, |body| body.strip_suffix('\r').unwrap_or(body))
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
                                runs.push(crate::render::provenance::Run {
                                    kind: crate::render::provenance::Kind::Copied,
                                    rendered: 0..painted,
                                    source: source_start..source_start + painted,
                                });
                            }
                            // Wrapped producers already supply their terminal
                            // proof. Clipped rows prove it only at the full body.
                            if exact && painted == body_end && terminator.is_some() {
                                runs.push(crate::render::provenance::Run {
                                    kind: crate::render::provenance::Kind::Hidden,
                                    rendered: painted..painted,
                                    source: source_start + body_end..end,
                                });
                            }
                        },
                    );
                }
                if folded {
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
                if !truncated {
                    if let Some(literal) = literal.filter(|row| row.indent > 0) {
                        canvas.text_face(
                            screen_row,
                            literal.indent - 1,
                            "↪",
                            1,
                            &faces::LINE_WRAP_CONTINUATION,
                        );
                    }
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
                if let Some((hover_row, start, end)) = self.hovered_link {
                    if hover_row == local_row
                        && self
                            .visible_links
                            .iter()
                            .any(|hit| hit.row == hover_row && hit.start == start && hit.end == end)
                    {
                        canvas.patch(screen_row, start, end, Patch::face(&faces::LINK_HOVER));
                    }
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
            draw_query_prompt(
                &mut canvas.region(layout.panel.prompt),
                0,
                &prompt,
                &picker.query,
                picker.input_cursor,
                layout.panel.prompt.width,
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
            draw_query_prompt(
                &mut canvas.region(layout.panel.prompt),
                0,
                &prompt,
                &search.query,
                search.input_cursor,
                layout.panel.prompt.width,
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
        self.draw_footer(canvas, layout.rects.modeline);
        Ok(())
    }

    fn modeline_text(&mut self, width: usize) -> &str {
        self.modeline.text(
            &self.buffer.path_label,
            self.buffer.major_mode,
            width,
            self.resource.stale(),
            "",
        )
    }

    fn draw_footer(&mut self, canvas: &mut Canvas, rect: canvas::Rect) {
        let footer = self.modeline_text(rect.width);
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
            .map_or(text, |text| text.strip_suffix('\r').unwrap_or(text))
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
            0 | ov_render::Face::DEFAULT_COLOR => canvas::DEFAULT_COLOR,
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
        let byte = self.source_point()?.byte().checked_sub(start)?;
        CommentLinks::parse_with_syntax(raw, 0, self.buffer.comment_link_syntax)
            .links
            .iter()
            .find(|link| link.source.contains(&byte))
            .map(|link| buffer::SelectedLink {
                anchor: false,
                target: ov_text::sanitize_text(std::borrow::Cow::Borrowed(&link.target))
                    .into_owned(),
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
            target: ov_text::sanitize_text(std::borrow::Cow::Borrowed(&link.target)).into_owned(),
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
    fn put_character_point(&mut self, byte: usize) {
        self.install_source_anchor(super::cell_map::Hit {
            byte,
            affinity: crate::document::Affinity::Before,
        });
    }
}

impl super::window::WindowInput for SourceView {}

impl super::window::WindowPaint for SourceView {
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
        self.modeline_text(layout.rects.modeline.width);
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
        if let Some(message) = self.tree_unavailable_message() {
            self.echo_message = Some(message.to_owned().into());
            false
        } else {
            true
        }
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
    fn label_spans(&self, qualified: bool) -> &[crate::source_outline::LabelSpan] {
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
    folded: &'a HashSet<usize>,
}
impl super::outline_tree::OutlineFoldEntries for Vec<crate::source_outline::Symbol> {
    fn fold_key(&self, entry: usize) -> usize {
        entry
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
            .is_some_and(|node| self.folded.contains(&node));
        &self.lines[entry * 2 + usize::from(folded)]
    }
    fn search_text(&self, entry: usize) -> std::borrow::Cow<'_, str> {
        let node = self.projection.node(entry).unwrap();
        if self.symbols[node].preamble {
            return self.symbols[node].label.as_str().into();
        }
        let folded = self.folded.contains(&node);
        if let Some(row) = self
            .lines
            .get(entry * 2 + usize::from(folded))
            .filter(|row| !row.is_empty())
        {
            return ov_text::strip_ansi(row).into();
        }
        let mut row = String::new();
        write_source_tree_row(&mut row, &self.symbols[node], folded, false);
        row.into()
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
mod tests {
    use super::super::motion::half_page;
    use super::super::preview::PreviewOptions;

    use super::*;
    use crate::tui::{
        keymap::{Command, Keymap, Mode, Resolution},
        narrowing,
    };

    #[test]
    fn linked_line_projection_matches_drawing_links_then_projecting() {
        // Whole-file projection and both search paths share this one step.
        let syntax: &dyn crate::mode::CommentLinks = &crate::mode::CommonCommentLinks;
        let options = crate::tui::line_layout::WrapOptions::default();
        for display in [
            "let x = 1; // see [[https://a.org/x][docs]] and https://b.org/y",
            "\tfn 表() {} // [[file:a.rs::7][日本]] tail",
            "no links here\u{7} at all",
        ] {
            let raw = format!("{display}\n");
            let expected_links = CommentLinks::parse(display, 0);
            let styled = expected_links.style(display);
            let source = buffer::LiteralSource {
                raw: &raw,
                display,
                hidden: &expected_links.hidden,
            };
            for (width, wrapped) in [(12, true), (54, true), (54, false)] {
                let mut projector = buffer::LiteralProjector::new(width, options, wrapped);
                let (line, links) =
                    CommentLinks::project_line(&mut projector, display, &raw, Some(syntax), || {
                        Ok(())
                    })
                    .unwrap();
                assert_eq!(links, expected_links);
                let expected = if wrapped {
                    buffer::LiteralLine::project_source_with_options_checked(
                        &styled,
                        width,
                        source,
                        options,
                        || Ok(()),
                    )
                } else {
                    buffer::LiteralLine::project_source_for_slicing_checked(&styled, source, || {
                        Ok(())
                    })
                }
                .unwrap();
                assert_eq!(line.plain, expected.plain, "{display} at {width}");
                assert_eq!(line.rows.len(), expected.rows.len());
                for (row, want) in line.rows.iter().zip(&expected.rows) {
                    assert_eq!(row.text, want.text);
                    assert_eq!(row.columns, want.columns);
                    assert_eq!(row.positions, want.positions);
                }
            }
        }
        assert!(!CommentLinks::parse("// [[https://a.org][x]]", 0)
            .hidden
            .is_empty());
    }

    #[test]
    fn pending_source_query_edits_keep_the_last_accepted_occurrence_anchor() {
        for width in [100, 54] {
            let link = FileLink {
                path: "pending-anchor.rs".into(),
                revision: None,
                line: None,
                search: None,
                column: None,
            };
            let text = (0..40)
                .map(|line| format!("// needle occurrence {line:02}\n"))
                .collect::<String>();
            let resource = crate::resource::ResourceData::new(text.as_bytes().to_vec(), None);
            let mut view = SourceView::from_resource(
                &link,
                &crate::mode::FUNDAMENTAL_MODE,
                width,
                30,
                None,
                resource,
            )
            .unwrap();
            view.start_search(false);
            view.search_mut().unwrap().query = "need".into();
            view.refresh_search();
            view.wait_for_search_work();
            for _ in 0..3 {
                view.step_search(1, true);
            }
            assert_eq!(view.point, 4);
            for ch in ['l', 'e'] {
                view.search_mut().unwrap().query.push(ch);
                view.refresh_search();
                assert!(view.search().unwrap().occurrences.occurrences.is_empty());
            }
            view.wait_for_search_work();
            assert_eq!(view.point, 4, "a second pending edit keeps the accepted occurrence rather than starting after its end");
            assert_eq!(
                view.source_point().unwrap().byte(),
                text.match_indices("needle").nth(3).unwrap().0 + 6
            );
        }
    }

    #[test]
    fn reopened_forward_source_search_uses_accepted_point_instead_of_cached_selection() {
        for width in [100, 54] {
            let link = FileLink {
                path: "reopen-point.rs".into(),
                revision: None,
                line: None,
                search: None,
                column: None,
            };
            let text = (0..40)
                .map(|line| format!("// needle occurrence {line:02}\n"))
                .collect::<String>();
            let resource = crate::resource::ResourceData::new(text.as_bytes().to_vec(), None);
            let mut view = SourceView::from_resource(
                &link,
                &crate::mode::FUNDAMENTAL_MODE,
                width,
                30,
                None,
                resource,
            )
            .unwrap();
            view.start_search(false);
            view.search_mut().unwrap().query = "needle".into();
            view.refresh_search();
            view.wait_for_search_work();
            for _ in 0..3 {
                view.step_search(1, true);
            }
            assert_eq!(view.point, 4);
            view.apply_line_search_action(
                super::super::search_ui::SearchKeyAction::Accept,
                None,
                None,
                None,
            );
            let accepted = view.source_point().unwrap().byte();
            assert_eq!(accepted, text.match_indices("needle").nth(3).unwrap().0 + 6);
            view.start_search(false);
            view.search_mut().unwrap().query = "needle".into();
            view.refresh_search();
            view.wait_for_search_work();
            assert_eq!(
                view.point, 5,
                "forward search begins after the accepted endpoint"
            );
            assert_eq!(
                view.source_point().unwrap().byte(),
                text.match_indices("needle").nth(4).unwrap().0 + 6
            );
        }
    }

    #[test]
    fn source_style_admission_cannot_consume_a_semantic_search_publication() {
        let link = FileLink {
            path: "search-admission.rs".into(),
            revision: None,
            line: None,
            search: None,
            column: None,
        };
        let resource =
            crate::resource::ResourceData::new(b"// needle one\n// needle two\n".to_vec(), None);
        let mut view = SourceView::from_resource(
            &link,
            &crate::mode::FUNDAMENTAL_MODE,
            100,
            30,
            None,
            resource,
        )
        .unwrap();
        view.wait_until("idle source", |view| !view.waiting());
        view.start_search(false);
        view.search_mut().unwrap().query = "needle".into();
        view.refresh_search();
        view.search_work.as_ref().unwrap().wait_finished();
        assert!(buffer::StyledRows::visible_rows_styled(&mut view));
        assert!(
            view.search_work_pending(),
            "style probes cannot consume a result after composing old search state"
        );
        assert!(view.search().unwrap().occurrences.occurrences.is_empty());
        assert!(
            view.poll(),
            "the ordinary owner must report the semantic redraw"
        );
        assert_eq!(view.search().unwrap().occurrences.occurrences.len(), 2);
    }

    #[test]
    fn idle_source_search_reopen_remains_waiting_until_its_result_is_adopted() {
        for width in [100, 54] {
            let link = FileLink {
                path: "idle-search.rs".into(),
                revision: None,
                line: None,
                search: None,
                column: None,
            };
            let resource = crate::resource::ResourceData::new(
                (0..40)
                    .map(|line| format!("// needle occurrence {line:02}\n"))
                    .collect::<String>()
                    .into_bytes(),
                None,
            );
            let mut view = SourceView::from_resource(
                &link,
                &crate::mode::FUNDAMENTAL_MODE,
                width,
                30,
                None,
                resource,
            )
            .unwrap();
            view.wait_until("idle syntax", |view| !view.waiting());
            for cycle in 0..4 {
                view.start_search(false);
                view.search_mut().unwrap().query = "needle".into();
                view.refresh_search();
                assert!(
                    view.waiting(),
                    "the idle owner must poll a newly pending search"
                );
                view.wait_until("search result", |view| !view.waiting());
                assert_eq!(view.search().unwrap().occurrences.occurrences.len(), 40);
                for _ in 0..3 {
                    view.step_search(1, true);
                }
                view.resize(if cycle % 2 == 0 { 54 } else { 100 }, 30);
                view.apply_line_search_action(
                    if cycle % 2 == 0 {
                        super::super::search_ui::SearchKeyAction::Accept
                    } else {
                        super::super::search_ui::SearchKeyAction::Cancel
                    },
                    None,
                    None,
                    None,
                );
                view.wait_until("closed search", |view| !view.waiting());
                assert!(view.search().is_none());
            }
        }
    }

    #[test]
    fn source_search_query_edit_preserves_the_authoritative_warm_selection() {
        for width in [100, 54] {
            let link = FileLink {
                path: "query-anchor.rs".into(),
                revision: None,
                line: None,
                search: None,
                column: None,
            };
            let text = "needle first\nneedle second\n";
            let resource = crate::resource::ResourceData::new(text.as_bytes().to_vec(), None);
            let mut view = SourceView::from_resource(
                &link,
                &crate::mode::FUNDAMENTAL_MODE,
                width,
                30,
                None,
                resource,
            )
            .unwrap();
            view.start_search(false);
            view.search_mut().unwrap().query = "need".into();
            view.refresh_search();
            view.wait_for_search_work();
            view.step_search(1, true);
            assert!(
                !view.search_work_pending(),
                "a prepared visible row proves warm selection immediately"
            );
            assert_eq!(view.point, 2);
            view.search_mut().unwrap().query.push('l');
            view.refresh_search();
            view.wait_for_search_work();
            assert_eq!(
                view.point, 2,
                "derived cache selection cannot override the captured UI selection"
            );
            assert_eq!(
                view.source_point().unwrap().byte(),
                text.find("needle second").unwrap() + 5
            );
            view.prepare_worker_view();
            view.apply_line_search_action(
                super::super::search_ui::SearchKeyAction::Cancel,
                None,
                None,
                None,
            );
            view.wait_for_search_work();
            assert_eq!(
                view.point, 1,
                "private preparation restores locally without publishing canonical folds"
            );
            assert!(!view.publish_folds);
        }
    }

    #[test]
    fn source_isearch_worker_rejects_stale_queries_and_geometry_without_stale_counts() {
        for width in [100, 54] {
            let link = FileLink {
                path: "search-worker.rs".into(),
                revision: None,
                line: None,
                search: None,
                column: None,
            };
            let resource = crate::resource::ResourceData::new(
                b"alpha needle\nbeta needle\ngamma target\n".to_vec(),
                None,
            );
            let mut view = SourceView::from_resource(
                &link,
                &crate::mode::FUNDAMENTAL_MODE,
                width,
                30,
                None,
                resource,
            )
            .unwrap();
            view.start_search(false);
            view.search_mut().unwrap().query = "needle".into();
            view.refresh_search();
            assert!(view.search_work_pending());
            assert!(view.search().unwrap().occurrences.occurrences.is_empty());
            view.search_mut().unwrap().query = "target".into();
            view.refresh_search();
            view.resize(if width == 100 { 54 } else { 100 }, 30);
            view.wait_for_search_work();
            assert_eq!(view.search().unwrap().query, "target");
            assert_eq!(view.search().unwrap().occurrences.occurrences.len(), 1);
            assert_eq!(view.point, 3);
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                for _ in 0..32 {
                    assert!(!view.poll_search_work());
                    assert!(!view.search_work_pending());
                }
            });
            assert_eq!(allocations, 0);
            view.search_mut().unwrap().query = "needle".into();
            view.refresh_search();
            view.apply_line_search_action(
                super::super::search_ui::SearchKeyAction::Cancel,
                None,
                None,
                None,
            );
            assert!(view.search().is_none());
            view.wait_for_search_work();
            assert_eq!(
                view.point, 1,
                "cancel cannot adopt an obsolete query landing"
            );
        }
    }

    #[test]
    fn cursor_install_uses_prepared_column_at_a_long_lines_wrapped_tail() {
        let text = format!("{}Z\nnext\n", "λ".repeat(16_384));
        let byte = text.find('Z').unwrap();
        let link = FileLink {
            path: PathBuf::from("cursor-column.txt"),
            revision: None,
            line: None,
            search: None,
            column: None,
        };
        let resource = crate::resource::ResourceData::new(text.into_bytes(), None);
        let mut view = SourceView::from_resource(
            &link,
            &crate::mode::FUNDAMENTAL_MODE,
            54,
            30,
            None,
            resource,
        )
        .unwrap();
        view.show_line(2);
        let hit = super::super::cell_map::Hit {
            byte,
            affinity: crate::document::Affinity::Before,
        };
        assert_eq!(
            view.bounded_source_column(1, byte, hit.affinity),
            Some(16_385)
        );
        assert!(view.install_source_anchor(hit));
        assert_eq!(view.point_column, Some((1, 16_385)));
        assert_eq!(view.source_point().unwrap().byte(), byte);
        let next = super::super::cell_map::Hit {
            byte: byte + 2,
            affinity: hit.affinity,
        };
        assert!(view.install_source_anchor(next));
        assert!(view.install_source_anchor(hit));
        // Both physical lines share a syntax chunk. Install its worker result
        // before measuring warm movement rather than pending highlight demand.
        view.wait_for_first_viewport(&WorkerPermit::for_test())
            .unwrap();
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..20 {
                assert!(view.install_source_anchor(next));
                assert!(view.install_source_anchor(hit));
            }
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    fn cursor_install_defers_unindexed_sanitized_scalar_columns() {
        let text = format!("{}\u{80}Z\nnext\n", "λ".repeat(5_000));
        let byte = text.find('Z').unwrap();
        let link = FileLink {
            path: PathBuf::from("cursor-sanitized.txt"),
            revision: None,
            line: None,
            search: None,
            column: None,
        };
        let resource = crate::resource::ResourceData::new(text.into_bytes(), None);
        let mut view = SourceView::from_resource(
            &link,
            &crate::mode::FUNDAMENTAL_MODE,
            54,
            30,
            None,
            resource,
        )
        .unwrap();
        view.show_line(2);
        let affinity = crate::document::Affinity::Before;
        assert!(!Arc::ptr_eq(
            &view.buffer.source,
            &view.buffer.resource.bytes
        ));
        assert_eq!(view.bounded_source_column(1, byte, affinity), None);
        assert!(view.install_source_anchor(super::super::cell_map::Hit { byte, affinity }));
        assert_eq!(view.point_column, None);
        assert_eq!(view.source_point().unwrap().byte(), byte);
        assert_eq!(view.editor_column(), 5_002);
        assert_eq!(view.current_mark().column, 5_002);
    }

    #[test]
    fn resource_source_views_share_bytes_and_line_facts_but_not_workers_or_windows() {
        let source = "fn first() {\n    let one = 1;\n}\nfn second() {}\n";
        let path = std::env::temp_dir().join(format!("ov-shared-source-{}.rs", std::process::id()));
        let link = FileLink {
            path: path.clone(),
            revision: Some("immutable-fixture".to_owned()),
            line: None,
            search: None,
            column: None,
        };
        let resource =
            crate::resource::ResourceData::new(source.as_bytes().to_vec(), link.revision.clone());
        let mut first =
            SourceView::from_resource(&link, mode_for(&path), 100, 30, None, resource.clone())
                .unwrap();
        let mut second =
            SourceView::from_resource(&link, mode_for(&path), 54, 12, None, resource.clone())
                .unwrap();
        first.wait_for_outline();
        second.wait_for_outline();
        assert!(Arc::ptr_eq(&first.buffer.resource, &second.buffer.resource));
        assert!(Arc::ptr_eq(&first.buffer.source, &resource.bytes));
        assert!(Arc::ptr_eq(
            &second.buffer.line_starts,
            &resource.line_starts
        ));
        assert!(!Arc::ptr_eq(&first.worker_token, &second.worker_token));
        second.point = 4;
        second.top = 2;
        second.zoom = Some(1);
        second.folded.insert(0);
        second.start_search(false);
        assert_eq!((first.point, first.top, first.zoom), (1, 0, None));
        assert!(first.folded.is_empty());
        assert!(first.search().is_none());
        assert_eq!(
            first.buffer.resource.revision.as_deref(),
            Some("immutable-fixture")
        );
        assert_eq!(first.worker_setup.source.as_slice(), source.as_bytes());
    }

    #[test]
    fn source_painted_link_columns_map_from_offset_body() {
        use super::super::window::MouseTarget;
        let (mut view, path) = open_ready(
            "offset-link",
            "rs",
            "// https://example.test/one\nfn body() {}\n",
            None,
        );
        view.resize(100, 30);
        let mut layout = view.frame_layout();
        layout.rects.body.x += 7;
        layout.rects.body.width -= 7;
        let mut canvas = Canvas::new(100, 30);
        view.draw_in(&mut canvas, layout, Instant::now()).unwrap();
        let hit = view
            .visible_links
            .iter()
            .find(|hit| hit.target == "https://example.test/one")
            .unwrap()
            .clone();
        let body = layout
            .body_input(MouseTarget::Window(layout.window))
            .unwrap();
        let click = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: (body.origin.0 + hit.start) as u16,
            row: hit.row as u16,
            modifiers: KeyModifiers::NONE,
        };
        view.handle_in(
            Event::Mouse(click),
            Some((layout, MouseTarget::Window(layout.window))),
        );
        assert_eq!(view.take_pending_link().unwrap().0, hit.target);
        view.handle_in(
            Event::Mouse(MouseEvent { column: 0, ..click }),
            Some((layout, MouseTarget::Window(layout.window))),
        );
        assert!(view.take_pending_link().is_none());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn source_body_hits_use_presented_bounds_after_resize() {
        use super::super::window::MouseTarget;
        let source = (0..40)
            .map(|i| format!("fn item{i}() {{}}\n"))
            .collect::<String>();
        let (mut view, path) = open_ready("presented-body", "rs", &source, None);
        view.resize(54, 6);
        let layout = view.frame_layout();
        let target = MouseTarget::Window(layout.window);
        let mut canvas = Canvas::new(54, 6);
        view.draw_in(&mut canvas, layout, Instant::now()).unwrap();
        view.resize(100, 30);
        let before = view.point;
        for (column, row) in [(2, 8), (54, 2), (2, layout.echo.y as u16)] {
            view.handle_in(
                Event::Mouse(MouseEvent {
                    kind: MouseEventKind::Down(MouseButton::Left),
                    column,
                    row,
                    modifiers: KeyModifiers::NONE,
                }),
                Some((layout, target)),
            );
            assert_eq!(
                view.point, before,
                "new requested geometry is not a hit allocation"
            );
        }
        let body = layout.body_input(target).unwrap();
        view.handle_in(
            Event::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 2,
                row: (body.visible.y + 1) as u16,
                modifiers: KeyModifiers::NONE,
            }),
            Some((layout, target)),
        );
        assert_eq!(view.point, view.visible.line_at(view.top + 1).unwrap());
        let large = view.frame_layout();
        view.resize(54, 6);
        view.top = 0;
        view.handle_in(
            Event::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 2,
                row: 8,
                modifiers: KeyModifiers::NONE,
            }),
            Some((large, target)),
        );
        // Screen row 8 through the large layout's own body and header.
        assert_eq!(
            view.point,
            view.visible
                .line_at(large.content_top(0) + 8 - large.rects.body.y)
                .unwrap(),
            "old large body survives a smaller request"
        );
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn rust_outline_tree_and_menu_share_keyword_and_name_faces() {
        let (mut view, path) = open_ready(
            "outline-syntax-faces",
            "rs",
            "struct Widget;\nimpl Widget {\n    fn run(&self) {}\n}\n",
            None,
        );
        view.wait_for_outline();
        view.resize(80, 24);
        let mut text = String::with_capacity(512);
        for symbol in view.outline.iter() {
            for qualified in [false, true] {
                text.clear();
                super::super::outline_tree::write_label(symbol, qualified, &mut text);
                let mut canvas = Canvas::new(80, 1);
                canvas.text(0, 0, &text, 80);
                let plain = if qualified {
                    &symbol.qualified
                } else {
                    &symbol.label
                };
                assert_eq!(canvas.row_text(0).trim_end(), plain);
                for span in if qualified {
                    &symbol.qualified_spans
                } else {
                    &symbol.label_spans
                } {
                    let at = plain[..span.bytes.start].chars().count();
                    let expected = match span.role {
                        crate::source_outline::LabelRole::Keyword => faces::OUTLINE_KEYWORD,
                        crate::source_outline::LabelRole::Name => SYMBOL_STYLE,
                    };
                    assert_eq!(
                        canvas.palette.rgb_of(canvas.row(0)[at].fg),
                        expected.get().fg
                    );
                }
            }
            write_source_tree_row(&mut text, symbol, false, true);
        }
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..20 {
                for symbol in view.outline.iter() {
                    write_source_tree_row(&mut text, symbol, false, true);
                }
            }
        });
        assert_eq!(allocations, 0, "warm outline label formatting allocated");
        key(&mut view, KeyCode::Char('t'), KeyModifiers::ALT);
        let mut canvas = Canvas::new(80, 24);
        view.draw(&mut canvas).unwrap();
        let panel = view.frame_layout().panel.candidates;
        let at = panel.x + super::super::search_ui::RESULT_INDENT + 7;
        assert_eq!(
            canvas.palette.rgb_of(canvas.row(panel.y)[at].fg),
            faces::OUTLINE_KEYWORD.get().fg
        );
        assert_eq!(
            canvas.palette.rgb_of(canvas.row(panel.y)[at + 7].fg),
            SYMBOL_STYLE.get().fg
        );
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn rust_outline_faces_compose_with_selection_focus_and_search() {
        use super::super::{current_line::cell_background, outline_tree::OutlineTree};
        use ov_render::Face;
        let (mut view, path) = open_ready("outline-face-overlays", "rs", "fn run() {}\n", None);
        view.wait_for_outline();
        view.resize(80, 24);
        let mut symbol = view.outline[0].clone();
        let mut text = String::new();
        super::super::outline_tree::write_label(&symbol, false, &mut text);
        symbol.label = text;
        let entries = vec![symbol];
        let tree = OutlineTree::new(1);
        let viewport = TreeViewport {
            body_start: 0,
            height: 1,
            width: 80,
        };
        for focused in [true, false] {
            let mut canvas = Canvas::new(80, 1);
            tree.draw(&entries, &mut canvas, viewport, None, focused, true);
            assert_eq!(
                canvas.palette.rgb_of(canvas.row(0)[0].fg),
                faces::OUTLINE_KEYWORD.get().fg
            );
            assert_eq!(
                canvas.palette.rgb_of(canvas.row(0)[3].fg),
                SYMBOL_STYLE.get().fg
            );
            assert_eq!(cell_background(&canvas, 0, 3), faces::SELECTED_LINE.bg);
            assert_eq!(canvas.row(0)[3].attrs & Face::BOLD != 0, focused);
            assert_eq!(canvas.row(0)[3].attrs & Face::DIM != 0, !focused);
            for (query, at, other, expected_other) in [
                ("fn", 0, 3, SYMBOL_STYLE),
                ("run", 3, 0, faces::OUTLINE_KEYWORD),
            ] {
                let search = SourceTreeSearch {
                    query: query.to_owned(),
                    input_cursor: query.len(),
                    matches: vec![0],
                    selected: 0,
                    origin_cursor: 0,
                    origin_top: 0,
                    direction: 1,
                };
                canvas.begin_frame(80, 1);
                tree.draw(
                    &entries,
                    &mut canvas,
                    viewport,
                    Some(&search),
                    focused,
                    true,
                );
                assert_eq!(
                    canvas.palette.rgb_of(canvas.row(0)[at].fg),
                    faces::SEARCH_CURRENT_MATCH.get().fg
                );
                assert_eq!(
                    canvas.palette.rgb_of(canvas.row(0)[other].fg),
                    expected_other.get().fg
                );
                assert_eq!(canvas.row(0)[at].attrs & Face::BOLD != 0, focused);
                assert_eq!(canvas.row(0)[at].attrs & Face::DIM != 0, !focused);
            }
        }
        key(&mut view, KeyCode::Char('t'), KeyModifiers::ALT);
        for ch in ['r', 'u', 'n'] {
            key(&mut view, KeyCode::Char(ch), KeyModifiers::NONE);
        }
        let mut canvas = Canvas::new(80, 24);
        view.draw(&mut canvas).unwrap();
        let panel = view.frame_layout().panel.candidates;
        let at = panel.x + super::super::search_ui::RESULT_INDENT + 7;
        assert_eq!(
            canvas.palette.rgb_of(canvas.row(panel.y)[at].fg),
            faces::OUTLINE_KEYWORD.get().fg
        );
        assert_eq!(
            canvas.palette.rgb_of(canvas.row(panel.y)[at + 3].fg),
            faces::SEARCH_CURRENT_MATCH.get().fg
        );
        assert!(canvas.row_text(panel.y).contains("fn run"));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn shifted_source_mouse_hits_links_columns_and_hover_paint() {
        use super::super::window::{FrameId, FrameLayout, PanelRequest, WindowId};
        let (mut view, path) = open_ready(
            "shifted-mouse",
            "rs",
            "// See [[https://example.com][target]].\nfn unique() {}\n",
            None,
        );
        view.resize(40, 10);
        let layout = FrameLayout::in_rect(
            FrameId(2),
            WindowId::at(3),
            canvas::Rect {
                x: 7,
                y: 3,
                width: 40,
                height: 10,
            },
            PanelRequest::default(),
            0,
        )
        .with_initial_header(view.initial_headerless_end(), view.top);
        let mut frame = Canvas::new(60, 18);
        view.draw_in(&mut frame, layout, Instant::now()).unwrap();
        let hit = view.visible_links[0].clone();
        assert_eq!((hit.row, hit.start), (0, 7));
        let at = |kind, row: usize, column: usize| {
            Event::Mouse(
                layout
                    .route_mouse(MouseEvent {
                        kind,
                        row: (layout.rects.total.y + row) as u16,
                        column: (layout.rects.total.x + column) as u16,
                        modifiers: KeyModifiers::NONE,
                    })
                    .unwrap()
                    .event,
            )
        };
        view.handle(at(MouseEventKind::Moved, hit.row, hit.start));
        view.wait_for_search_work();
        assert_eq!(view.hovered_link, Some((hit.row, hit.start, hit.end)));
        view.draw_in(&mut frame, layout, Instant::now()).unwrap();
        let cell = frame.row(layout.rects.total.y + hit.row)[layout.rects.total.x + hit.start];
        assert_eq!(frame.palette.rgb_of(cell.bg), faces::LINK_HOVER.get().bg);
        view.handle(at(
            MouseEventKind::Down(MouseButton::Left),
            hit.row,
            hit.start,
        ));
        view.wait_for_search_work();
        assert_eq!(
            view.take_pending_link(),
            Some(("https://example.com".to_owned(), false))
        );
        view.handle(at(MouseEventKind::Down(MouseButton::Left), hit.row + 1, 4));
        view.wait_for_search_work();
        assert_eq!((view.point, view.editor_column()), (2, 5));
        assert!(view.hovered_link.is_none());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn companion_pointer_excludes_contents_links_and_keeps_keyboard_focus() {
        use super::super::window::{self, CompanionView};
        let (mut view, path) = open_ready(
            "paired-pointer",
            "rs",
            "// [[https://example.com][target]]\nfn first() {}\nfn second() {}\n",
            None,
        );
        view.wait_for_outline();
        view.resize(100, 30);
        window::focus_companion(&mut view, true, false);
        window::focus_companion(&mut view, false, true);
        view.draw(&mut Canvas::new(100, 30)).unwrap();
        let hit = view.visible_links[0].clone();
        let layout = view.frame_layout();
        let pointer = |kind| {
            layout
                .route_mouse(MouseEvent {
                    kind,
                    row: (layout.rects.total.y + hit.row) as u16,
                    column: (layout.rects.body.x + hit.start) as u16,
                    modifiers: KeyModifiers::NONE,
                })
                .unwrap()
        };
        let routed = pointer(MouseEventKind::Moved);
        view.handle_in(Event::Mouse(routed.event), Some((layout, routed.target)));
        assert!(view.hovered_link.is_some());
        view.pointer_window(Some(true));
        assert!(view.hovered_link.is_none());
        let routed = pointer(MouseEventKind::Down(MouseButton::Left));
        view.handle_in(Event::Mouse(routed.event), Some((layout, routed.target)));
        assert!(view.take_pending_link().is_none());
        view.pointer_window(None);
        assert!(
            !view.tree_only(),
            "temporary pointer target leaves keyboard focus alone"
        );
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn source_companion_previews_cancel_and_accept_without_extra_marks() {
        use super::super::window::{self, CompanionView};
        for width in [100, 54] {
            let text = (0..80)
                .map(|i| format!("fn item_{i}() {{}}\n"))
                .collect::<String>();
            let (mut view, path) = open_ready("source-pair", "rs", &text, None);
            view.wait_for_outline();
            view.resize(width, 30);
            view.point_to_row(3);
            let origin = view.current_mark();
            key(&mut view, KeyCode::Char('t'), KeyModifiers::NONE);
            if !view.tree_only() {
                key(&mut view, KeyCode::Char('t'), KeyModifiers::NONE);
            }
            assert!(view.tree_only());
            assert_eq!(view.frame_layout().companion.is_some(), width == 100);
            view.tree.cursor = 60;
            window::synchronize_companion(&mut view);
            assert_eq!(view.point, view.outline[60].line);
            assert!(view.top > 0);
            assert!(view.marks.is_empty());
            key(&mut view, KeyCode::Esc, KeyModifiers::NONE);
            assert_eq!(view.current_mark(), origin);
            window::focus_companion(&mut view, true, false);
            view.tree.cursor = 50;
            window::synchronize_companion(&mut view);
            key(&mut view, KeyCode::Enter, KeyModifiers::NONE);
            assert_eq!(view.marks, vec![origin]);
            assert!(!view.tree_only());
            assert!(view.companion().unwrap().shown);
            std::fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn source_gap_inside_parent_selects_following_child() {
        use super::super::window::CompanionView;
        let (mut view, path) = open_ready(
            "nested-gap",
            "rs",
            "impl Unit {\n fn first() {}\n\n fn second() {}\n}\n",
            None,
        );
        view.wait_for_outline();
        assert_eq!(view.outline.len(), 3);
        view.point = 3;
        assert_eq!(view.current_symbol_index(), Some(0));
        assert_eq!(view.contents_entry(), Some(2));
        view.point = 5;
        assert_eq!(view.contents_entry(), Some(0));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn inactive_source_companion_clicks_jump_or_focus() {
        use super::super::{
            window::{self, CompanionView},
            ViewCommand,
        };
        let (mut view, path) = open_ready(
            "inactive-click",
            "rs",
            "// preamble\n\nfn first() {}\nfn second() {}\n",
            None,
        );
        view.wait_for_outline();
        view.resize(100, 30);
        key(&mut view, KeyCode::Char('t'), KeyModifiers::NONE);
        if !view.tree_only() {
            key(&mut view, KeyCode::Char('t'), KeyModifiers::NONE);
        }
        key(&mut view, KeyCode::Enter, KeyModifiers::NONE);
        let mut canvas = Canvas::new(100, 30);
        view.draw(&mut canvas).unwrap();
        let end = view.companion_label_end(1).unwrap();
        let click = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: end as u16,
            row: 2,
            modifiers: KeyModifiers::NONE,
        };
        let binding = window::inactive_companion_mouse(&view, click).unwrap();
        assert_eq!(binding.command, ViewCommand::AcceptTree);
        window::run_companion_mouse(&mut view, binding);
        assert!(!view.tree_only());
        assert_eq!(view.point, 3);
        let top = view.top;
        let binding = window::inactive_companion_mouse(
            &view,
            MouseEvent {
                row: 3,
                column: (view.companion_label_end(2).unwrap() + 1) as u16,
                ..click
            },
        )
        .unwrap();
        assert_eq!(binding.command, ViewCommand::ToggleTree);
        window::run_companion_mouse(&mut view, binding);
        assert!(view.tree_only());
        assert_eq!(view.tree.cursor, 1);
        assert_eq!(view.point, 3);
        assert_eq!(view.top, top);
        key(&mut view, KeyCode::Enter, KeyModifiers::NONE);
        let binding = window::inactive_companion_mouse(
            &view,
            MouseEvent {
                row: 1,
                column: 0,
                ..click
            },
        )
        .unwrap();
        window::run_companion_mouse(&mut view, binding);
        assert!(!view.tree_only());
        assert_eq!(view.point, 1);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn source_companion_ctrl_click_accepts_symbol_and_hides() {
        use super::super::window::{self, CompanionView, MouseTarget};
        let (mut view, path) = open_ready(
            "source-ctrl-click",
            "rs",
            "// preamble\n\nfn first() {}\nfn second() {}\n",
            None,
        );
        view.wait_for_outline();
        view.resize(100, 30);
        key(&mut view, KeyCode::Char('t'), KeyModifiers::NONE);
        if !view.tree_only() {
            key(&mut view, KeyCode::Char('t'), KeyModifiers::NONE);
        }
        key(&mut view, KeyCode::Enter, KeyModifiers::NONE);
        view.tree.top = 2;
        let layout = view.frame_layout();
        let target = MouseTarget::Companion(layout.window);
        let body = layout.body_input(target).unwrap();
        let mut canvas = Canvas::new(100, 30);
        view.draw_in(&mut canvas, layout, Instant::now()).unwrap();
        let click = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: view.companion_label_end(2).unwrap() as u16,
            row: body.origin.1 as u16,
            modifiers: KeyModifiers::CONTROL,
        };
        let binding = window::companion_node_click(&view, click, Some(body)).unwrap();
        window::run_companion_mouse(&mut view, binding);
        assert!(!view.companion().unwrap().shown);
        assert!(!view.tree_only());
        assert_eq!(view.point, 4);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn source_routed_clicks_select_front_matter_and_ignore_the_header() {
        for width in [100, 54] {
            let (mut view, path) = open_ready(
                "preamble-click",
                "rs",
                "// preamble\n// more preamble\nfn first() {}\nfn second() {}\n",
                None,
            );
            view.wait_for_outline();
            view.resize(width, 30);
            key(&mut view, KeyCode::Char('t'), KeyModifiers::NONE);
            if !view.tree_only() {
                key(&mut view, KeyCode::Char('t'), KeyModifiers::NONE);
            }
            key(&mut view, KeyCode::Down, KeyModifiers::NONE);
            let layout = view.frame_layout();
            let tree = layout.companion.unwrap_or(layout.rects);
            let at = |row| {
                layout
                    .route_mouse(MouseEvent {
                        kind: MouseEventKind::Down(MouseButton::Left),
                        column: tree.total.x as u16 + 2,
                        row: row as u16,
                        modifiers: KeyModifiers::NONE,
                    })
                    .unwrap()
                    .event
            };
            view.handle(Event::Mouse(at(tree.header.y)));
            view.wait_for_search_work();
            assert_eq!(view.tree.cursor, 1);
            let first = at(tree.body.y);
            view.handle(Event::Mouse(first));
            view.wait_for_search_work();
            assert_eq!(view.tree.cursor, 0);
            assert_eq!(view.point, 1);
            view.handle(Event::Mouse(first));
            view.wait_for_search_work();
            assert!(!view.tree_only());
            assert_eq!(view.point, 1);
            std::fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn imenu_preamble_uses_the_tree_face_and_keeps_match_italics() {
        let (mut view, path) = open_ready(
            "preamble-menu-face",
            "rs",
            "// preamble\nfn first() {}\n",
            None,
        );
        view.wait_for_outline();
        view.resize(80, 24);
        key(&mut view, KeyCode::Char('t'), KeyModifiers::ALT);
        let mut frame = Canvas::new(80, 24);
        view.draw(&mut frame).unwrap();
        let panel = view.frame_layout().panel.candidates;
        let column = panel.x + super::super::search_ui::RESULT_INDENT + 7;
        let cell = frame.row(panel.y)[column];
        assert!(frame.row_text(panel.y).contains("Front Matter"));
        assert_eq!(
            frame.palette.rgb_of(cell.fg),
            faces::OUTLINE_FRONT_MATTER.get().fg
        );
        assert_ne!(cell.attrs & ov_render::Face::ITALIC, 0);
        let ordinary = frame.row(panel.y + 1)[column];
        assert_eq!(
            frame.palette.rgb_of(ordinary.fg),
            faces::OUTLINE_KEYWORD.get().fg
        );
        assert_eq!(ordinary.attrs & ov_render::Face::ITALIC, 0);
        key(&mut view, KeyCode::Char('F'), KeyModifiers::NONE);
        view.draw(&mut frame).unwrap();
        let cell = frame.row(panel.y)[column];
        assert_eq!(
            frame.palette.rgb_of(cell.fg),
            faces::SEARCH_CURRENT_MATCH.get().fg
        );
        assert_ne!(cell.attrs & ov_render::Face::ITALIC, 0);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn header_parent_range_excludes_children_without_allocating() {
        let (mut view, path) = open_ready("header-parent-range", "rs",
            "fn outer() {\n let a = 1;\n fn first() {\n  let b = 2;\n }\n let c = 3;\n fn second() {\n  let d = 4;\n }\n let e = 5;\n}\n", None);
        view.wait_for_outline();
        let parent = view.symbol_index_at(2).unwrap();
        assert_ne!(view.symbol_index_at(4), Some(parent));
        assert_ne!(view.symbol_index_at(8), Some(parent));
        assert_eq!(view.symbol_index_at(6), Some(parent));
        let offset = view.buffer.line_starts[5];
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            assert_eq!(
                view.header_node_range(parent, offset),
                Some((view.buffer.line_starts[5], view.buffer.line_starts[6]))
            );
            view.frame_layout();
            view.frame_layout();
        });
        assert_eq!(allocations, 0);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn source_preamble_is_searchable_in_tree_and_imenu() {
        for width in [100, 54] {
            let (mut view, path) = open_ready(
                "source-preamble-search",
                "rs",
                "// preamble\n\nfn first() {}\nfn last() {}\n",
                None,
            );
            view.wait_for_outline();
            view.resize(width, 30);
            assert!(view.outline[0].preamble);
            assert_eq!((view.outline[0].line, view.outline[0].end_line), (1, 2));
            view.go_to(4);
            key(&mut view, KeyCode::Char('t'), KeyModifiers::ALT);
            for ch in "Front Matter".chars() {
                key(&mut view, KeyCode::Char(ch), KeyModifiers::NONE);
            }
            assert_eq!(view.picker.as_ref().unwrap().matches, [0]);
            assert_eq!(view.point, 1);
            key(&mut view, KeyCode::Esc, KeyModifiers::NONE);
            assert_eq!(view.point, 4);
            key(&mut view, KeyCode::Char('t'), KeyModifiers::ALT);
            for ch in "Front Matter".chars() {
                key(&mut view, KeyCode::Char(ch), KeyModifiers::NONE);
            }
            key(&mut view, KeyCode::Enter, KeyModifiers::NONE);
            assert_eq!(view.point, 1);
            view.go_to(4);
            super::super::window::focus_companion(&mut view, true, false);
            key(&mut view, KeyCode::Char('s'), KeyModifiers::CONTROL);
            for ch in "Front Matter".chars() {
                key(&mut view, KeyCode::Char(ch), KeyModifiers::NONE);
            }
            assert_eq!(view.tree_search().unwrap().matches, [0]);
            assert_eq!(view.tree.cursor, 0);
            key(&mut view, KeyCode::Esc, KeyModifiers::NONE);
            assert_eq!(view.tree.cursor, 2);
            std::fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn source_preamble_has_no_header_text_or_targets() {
        use super::super::header_line::{WithHeader, HEADER_HOLD};
        for width in [100, 54] {
            let (mut view, path) = open_ready(
                "preamble-header",
                "rs",
                "// preamble\n\nfn first() {}\nfn last() {}\n",
                None,
            );
            view.wait_for_outline();
            view.resize(width, 30);
            let now = Instant::now();
            assert!(view.outline[0].preamble);
            view.go_to(1);
            let (text, hits) = view.with_header(|header, view| header.row(view, width, now));
            assert!(ov_text::strip_ansi(&text).is_empty());
            assert!(hits.is_empty());
            view.go_to(3);
            let (text, hits) = view.with_header(|header, view| header.row(view, width, now));
            assert!(ov_text::strip_ansi(&text).contains("first"));
            assert_eq!(hits.len(), 1);
            view.header.note_pace(Some(now + Duration::from_secs(1)));
            view.go_to(1);
            view.with_header(|header, view| header.refresh(view, now));
            let (text, hits) =
                view.with_header(|header, view| header.row(view, width, now + HEADER_HOLD));
            assert!(ov_text::strip_ansi(&text).is_empty());
            assert!(hits.is_empty());
            super::super::window::focus_companion(&mut view, true, false);
            let (text, hits) = view
                .with_header(|header, view| header.row(view, width, now + Duration::from_secs(2)));
            assert!(ov_text::strip_ansi(&text).is_empty());
            assert!(hits.is_empty());
            std::fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn a_page_from_the_top_keeps_point_drawn_and_the_next_line_motion_still() {
        // Space from the top of a file that starts with `fn`: the header
        // appears over the first logical row and point stays drawn.
        let text: String = (0..8)
            .map(|index| {
                format!(
                    "fn item_{index:02}() {{\n{}}}\n\n",
                    "    // body\n".repeat(40)
                )
            })
            .collect();
        for width in [100, 54] {
            let (mut view, path) = open_ready("page-from-top", "rs", &text, None);
            view.wait_for_outline();
            view.resize(width, 30);
            let first_drawn = |view: &mut SourceView| {
                let mut frame = Canvas::new(width, 30);
                view.draw(&mut frame).unwrap();
                frame.row_text(view.frame_layout().rects.body.y)
            };
            key(&mut view, KeyCode::Char(' '), KeyModifiers::NONE);
            assert!(view.top > 0, "{width}");
            assert_eq!(view.frame_layout().rects.header.height, 1, "{width}");
            assert!(view.window_rows().shows_point(), "{width}: point hidden");
            let before = first_drawn(&mut view);
            key(&mut view, KeyCode::Down, KeyModifiers::NONE);
            assert!(view.window_rows().shows_point(), "{width}");
            assert_eq!(first_drawn(&mut view), before, "{width}: content jumped");
            std::fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn a_narrowed_window_has_no_header_at_its_node() {
        let (mut view, path) = open_ready(
            "narrow-header",
            "rs",
            "// lead\nfn first() {\n    let a = 1;\n    let b = 2;\n}\n",
            None,
        );
        view.wait_for_outline();
        let index = view
            .outline
            .iter()
            .position(|entry| !entry.preamble)
            .unwrap();
        view.zoom = Some(index);
        view.rebuild_visibility(0);
        view.top = 0;
        assert_eq!(view.frame_layout().rects.header.height, 0);
        let mut frame = Canvas::new(80, 24);
        view.draw(&mut frame).unwrap();
        assert!(frame.row_text(0).starts_with("fn first() {"));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_header_arriving_with_the_outline_keeps_point_on_screen() {
        let text: String = (0..8)
            .map(|index| {
                format!(
                    "fn marker_{index:02}() {{\n{}}}\n\n",
                    "    // body\n".repeat(60)
                )
            })
            .collect();
        let path = std::env::temp_dir().join(format!("ov-header-point-{}.rs", std::process::id()));
        std::fs::write(&path, &text).unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: None,
            search: None,
            column: None,
        };
        let mut view = SourceView::open(&link, 80, 24).unwrap();
        assert!(!view.outline_ready);
        let pending = view.frame_layout();
        assert_eq!(pending.rects.header.height, 0);
        // Point on the top body row while the header is still withheld: the
        // arriving header covers that row (decision-sticky-header), so the
        // window scrolls back the one row point needs.
        let rows = view.window_rows();
        view.go_to(40);
        view.top = view.visible_row();
        assert!(view.window_rows().shows_point());
        let top = view.top;
        view.wait_for_outline();
        assert_eq!(view.frame_layout().rects.header.height, 1);
        assert!(view.window_rows().shows_point(), "point left the window");
        assert_eq!(view.top, top - 1);
        assert_eq!(view.point, 40);

        // On the last body row the covering header moves nothing.
        let mut view = SourceView::open(&link, 80, 24).unwrap();
        view.go_to(40);
        view.top = view.visible_row() + 1 - rows.height;
        let top = view.top;
        view.wait_for_outline();
        assert_eq!(view.frame_layout().rects.header.height, 1);
        assert!(view.window_rows().shows_point());
        assert_eq!(view.top, top);

        // Point that a wheel scroll left off screen stays off screen.
        let mut view = SourceView::open(&link, 80, 24).unwrap();
        view.go_to(40);
        view.top = view.visible_row() - rows.height - 5;
        assert!(!view.window_rows().shows_point());
        let top = view.top;
        view.wait_for_outline();
        assert_eq!(view.top, top);
        assert!(!view.window_rows().shows_point());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn initial_source_frame_does_not_wait_for_the_outline() {
        use super::super::buffer::StyledRows;
        for text in ["// initial text\nfn first() {}\n", "fn first() {}\n"] {
            let path =
                std::env::temp_dir().join(format!("ov-preamble-ready-{}.rs", std::process::id()));
            std::fs::write(&path, text).unwrap();
            let link = FileLink {
                path: path.clone(),
                revision: None,
                line: None,
                search: None,
                column: None,
            };
            let mut view = SourceView::open(&link, 80, 24).unwrap();
            assert!(!view.outline_ready);
            assert!(!view.geometry_pending());
            let pending = view.frame_layout();
            assert_eq!(pending.rects.header.height, 0);
            assert_eq!(pending.content_top(view.top), view.top);
            let point = view.point;
            let top = view.top;
            view.wait_for_outline();
            let resolved = view.frame_layout();
            assert_eq!(view.point, point);
            assert_eq!(view.top, top);
            assert_eq!(resolved.rects.modeline, pending.rects.modeline);
            assert_eq!(resolved.echo, pending.echo);
            // At the top of the file the outline cannot change the layout,
            // whether or not the file starts with a symbol (decision-header-bof).
            assert_eq!(resolved.rects.body, pending.rects.body);
            assert_eq!(resolved.rects.header.height, 0);
            assert_eq!(resolved.content_top(view.top), view.top);
            std::fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn frame_fixture_fences_syntax_publication_after_demand_is_ready() {
        #[derive(Debug, PartialEq, Eq)]
        enum Progress {
            FenceQueued,
            Settled,
        }
        let source = "fn example() { let word = \"界\"; }\n".repeat(200);
        let (mut view, path) = open_ready("frame-fixture-fence", "rs", &source, None);
        view.resize(54, 24);
        view.wait_for_frame_fixture();
        let before = view.frame_fixture_state();
        let late = HighlightResult::Chunk {
            epoch: view.highlight_epoch,
            chunk: 0,
            visible: None,
            rows: Ok(Arc::clone(&view.cache[&0])),
            typed: view.typed_cache.get(&0).cloned(),
            syntax: view.worker_setup.syntax,
            approximate: false,
        };
        let gate = view.request.gate_fixture_publication(late);
        // The old fixture's predicate returns with a valid syntax result
        // held on the worker, despite installed outline and final geometry.
        view.wait_until("old highlighting readiness", |view| !view.waiting());
        assert_eq!(view.frame_fixture_state(), before);

        let (notify, progress) = mpsc::channel();
        let settling = WorkerJob::spawn("Source frame fixture fence", move |_| {
            view.wait_for_frame_fixture_observed(|| notify.send(Progress::FenceQueued).unwrap());
            notify.send(Progress::Settled).unwrap();
            Ok(view)
        });
        assert_eq!(progress.recv().unwrap(), Progress::FenceQueued);
        assert_eq!(
            progress.try_recv(),
            Err(mpsc::TryRecvError::Empty),
            "the fixture must wait while syntax publication is gated"
        );
        drop(gate);
        assert_eq!(progress.recv().unwrap(), Progress::Settled);
        let mut view = settling.wait_result().unwrap();
        let after = view.frame_fixture_state();
        assert!(
            after.0 > before.0,
            "queued syntax changed paint: {before:?} -> {after:?}"
        );
        assert_eq!(after.1, before.1, "syntax did not change final geometry");
        assert!(!view.poll(), "the fenced publication was already installed");
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn source_header_appears_past_the_first_symbol_line() {
        for width in [100, 54] {
            let text = format!(
                "{}fn first() {{\n{} }}\n",
                (0..12)
                    .map(|line| format!("// initial comment line {line:02} with enough text\n"))
                    .collect::<String>(),
                (0..24)
                    .map(|line| format!("    let value_{line} = {line};\n"))
                    .collect::<String>(),
            );
            let (mut view, path) = open_ready("source-preamble-geometry", "rs", &text, None);
            view.wait_for_outline();
            view.resize(width, 18);
            let initial = view.frame_layout();
            assert_eq!(initial.rects.header.height, 0);
            let mut frame = Canvas::new(width, 18);
            view.draw_in(&mut frame, initial, Instant::now()).unwrap();
            assert!(frame.row_text(0).contains("initial comment line 00"));

            let symbol = view.outline.iter().find(|entry| !entry.preamble).unwrap();
            // The header appears once the top row is past the symbol's
            // opening line (decision-header-bof).
            let boundary = view.visible.row_of(symbol.line).unwrap() + 1;
            view.go_to(symbol.line + 3);
            view.top = boundary - 1;
            let scroll_point = view.source_point();
            view.scroll(1);
            assert_eq!(view.top, boundary);
            assert_eq!(view.frame_layout().rects.header.height, 1);
            assert_eq!(view.source_point(), scroll_point);
            view.scroll(-1);
            assert_eq!(view.top, boundary - 1);
            assert_eq!(view.frame_layout().rects.header.height, 0);
            assert_eq!(view.source_point(), scroll_point);
            view.top = boundary;
            let covered = view.frame_layout();
            assert_eq!(covered.rects.header.height, 1);
            assert_eq!(covered.content_top(view.top), view.top + 1);
            let source_point = view.source_point();
            assert!(source_point.is_some());
            let mut covered_frame = Canvas::new(width, 18);
            view.draw_in(&mut covered_frame, covered, Instant::now())
                .unwrap();

            let full_body = covered.with_preview_chrome(true);
            let mut control = Canvas::new(width, 18);
            view.draw_in(&mut control, full_body, Instant::now())
                .unwrap();
            for row in covered.rects.body.y..covered.rects.body.y + covered.rects.body.height {
                assert_eq!(
                    covered_frame.row_text(row),
                    control.row_text(row),
                    "row {row}"
                );
            }
            assert_eq!(view.source_point(), source_point);

            view.top = 0;
            assert_eq!(view.frame_layout().rects.header.height, 0);
            std::fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn source_front_matter_and_gaps_use_outline_entries() {
        use super::super::window::{self, CompanionView};
        let text = "// preamble\n\nfn first() {}\n\n// between\nfn second() {}\n\n";
        for width in [100, 54] {
            let (mut view, path) = open_ready("source-front", "rs", text, None);
            view.wait_for_outline();
            view.resize(width, 30);
            assert_eq!(view.outline.len(), 3);
            window::focus_companion(&mut view, true, false);
            view.draw(&mut Canvas::new(width, 30)).unwrap();
            assert_eq!(ov_text::strip_ansi(&view.tree_lines[0]), "Front Matter");
            assert_eq!(view.tree.cursor, 0);
            key(&mut view, KeyCode::Down, KeyModifiers::NONE);
            window::synchronize_companion(&mut view);
            assert_eq!(view.point, 3);
            key(&mut view, KeyCode::Up, KeyModifiers::NONE);
            window::synchronize_companion(&mut view);
            assert_eq!(view.point, 1);
            window::focus_companion(&mut view, false, false);
            for line in [4, 5] {
                view.point = line;
                assert_eq!(view.contents_entry(), Some(2));
                window::focus_companion(&mut view, true, false);
                assert_eq!(view.tree.cursor, 2);
                assert_eq!(view.point, line);
                window::focus_companion(&mut view, false, false);
            }
            view.point = 3;
            assert_eq!(view.contents_entry(), Some(1));
            view.point = 7;
            assert_eq!(view.contents_entry(), Some(2));
            std::fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn source_companion_focus_round_trips_preserve_contents_until_movement() {
        use super::super::window::{self, CompanionView};
        let text = format!(
            "fn first() {{\n{}\n}}\nfn second() {{}}\n",
            " // body\n".repeat(60)
        );
        for width in [100, 54] {
            for shown in [false, true] {
                for exit in [KeyCode::Char('t'), KeyCode::Enter] {
                    let (mut view, path) = open_ready("source-focus-roundtrip", "rs", &text, None);
                    view.wait_for_outline();
                    view.resize(width, 30);
                    if shown {
                        key(&mut view, KeyCode::Char('t'), KeyModifiers::NONE);
                        if !view.tree_only() {
                            key(&mut view, KeyCode::Char('t'), KeyModifiers::NONE);
                        }
                        key(&mut view, KeyCode::Enter, KeyModifiers::NONE);
                    }
                    view.point = 15;
                    view.top = 8;
                    let origin = view.current_mark();
                    let header = view.header_segments(Instant::now());
                    assert!(!header.is_empty());
                    if !view.companion().is_some_and(|tree| tree.shown) {
                        key(&mut view, KeyCode::Char('t'), KeyModifiers::NONE);
                        assert_eq!(view.tree_focused(), width < 100);
                    }
                    if !view.tree_focused() {
                        key(&mut view, KeyCode::Char('t'), KeyModifiers::NONE);
                    }
                    window::synchronize_companion(&mut view);
                    assert_eq!(view.header_segments(Instant::now()), header);
                    assert_eq!((view.point, view.top), (15, 8));
                    key(&mut view, exit, KeyModifiers::NONE);
                    assert_eq!((view.point, view.top), (15, 8));
                    assert_eq!(view.current_mark(), origin);
                    key(&mut view, KeyCode::Char('t'), KeyModifiers::NONE);
                    assert!(view.tree_focused());
                    key(&mut view, KeyCode::Down, KeyModifiers::NONE);
                    window::synchronize_companion(&mut view);
                    assert_eq!(view.point, view.outline[1].line);
                    key(&mut view, KeyCode::Esc, KeyModifiers::NONE);
                    assert_eq!((view.point, view.top), (15, 8));
                    std::fs::remove_file(path).unwrap();
                }
            }
        }
    }

    #[test]
    fn source_companion_header_marks_focus_without_dimming_selected_lines() {
        use super::super::{
            current_line::cell_background,
            window::{self, CompanionView},
        };
        for width in [100, 54] {
            let (mut view, path) = open_ready(
                "companion-focus",
                "rs",
                "fn first() {\n // body\n}\nfn second() {}\n",
                None,
            );
            view.wait_for_outline();
            view.resize(width, 30);
            key(&mut view, KeyCode::Char('t'), KeyModifiers::NONE);
            if !view.tree_only() {
                key(&mut view, KeyCode::Char('t'), KeyModifiers::NONE);
            }
            let mut frame = Canvas::new(width, 30);
            for focused in [true, false, true] {
                window::focus_companion(&mut view, focused, false);
                frame.begin_frame(width, 30);
                view.draw(&mut frame).unwrap();
                let layout = view.frame_layout();
                if let Some(tree) = layout.companion {
                    assert_eq!(cell_background(&frame, tree.header.y, 1), faces::HEADER.bg);
                    let header_attrs = frame.row(tree.header.y)[1].attrs;
                    assert_eq!(header_attrs & ov_render::Face::BOLD != 0, focused);
                    assert_eq!(header_attrs & ov_render::Face::DIM != 0, !focused);
                    assert_eq!(
                        cell_background(&frame, tree.body.y + view.tree.cursor - view.tree.top, 1),
                        faces::SELECTED_LINE.bg
                    );
                    let row = view.visible.row_of(view.point).unwrap() - view.top;
                    assert_eq!(
                        cell_background(&frame, layout.rects.body.y + row, layout.rects.body.x),
                        faces::SELECTED_LINE.bg
                    );
                } else if focused {
                    assert_eq!(frame.row_text(0).trim(), "Outline");
                    assert_eq!(cell_background(&frame, 0, 1), faces::HEADER.bg);
                    assert_eq!(cell_background(&frame, 1, 1), faces::SELECTED_LINE.bg);
                }
            }
            view.pointer_window(Some(false));
            assert!(super::super::window::WindowPaint::companion_focused(&view));
            // Painting runs after pointer dispatch restores keyboard targeting.
            view.pointer_window(None);
            frame.begin_frame(width, 30);
            view.draw(&mut frame).unwrap();
            assert_eq!(cell_background(&frame, 0, 1), faces::HEADER.bg);
            std::fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn source_picker_previews_preserve_companion_state_without_drawing_it() {
        use super::super::window::{self, CompanionView};
        use super::buffer::PickerPanel;
        for width in [100, 54] {
            let (mut view, path) = open_ready(
                "preview-companion",
                "rs",
                "fn first() {}\nfn second() {}\n",
                None,
            );
            view.resize(width, 30);
            view.wait_for_outline();
            key(&mut view, KeyCode::Char('t'), KeyModifiers::NONE);
            if !view.tree_only() {
                key(&mut view, KeyCode::Char('t'), KeyModifiers::NONE);
            }
            view.tree.cursor = 1;
            window::synchronize_companion(&mut view);
            let saved = (view.tree.cursor, view.tree.top, view.tree_lines.builds);
            view.set_picker(Some(buffer::PickerRows {
                contents_only: true,
                rows: 10,
                current_line: true,
            }));
            let mut frame = Canvas::new(width, 30);
            for _ in 0..3 {
                window::synchronize_companion(&mut view);
                view.draw(&mut frame).unwrap();
            }
            assert!(!view.tree_focused());
            assert!(view.frame_layout().companion.is_none());
            assert_eq!(view.frame_layout().rects.body.width, width);
            assert_eq!(
                (view.tree.cursor, view.tree.top, view.tree_lines.builds),
                saved
            );
            assert!(view.tree.shown);
            view.set_picker(None);
            assert!(view.tree_focused());
            assert_eq!(view.frame_layout().companion.is_some(), width == 100);
            std::fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn source_companion_focus_keys_open_accept_and_hide() {
        use super::super::window::CompanionView;
        for (width, height, immediate_focus) in [(100, 30, false), (54, 30, true)] {
            let (mut view, path) = open_ready(
                "source-toggle",
                "rs",
                "fn first() {}\nfn second() {}\n",
                None,
            );
            view.wait_for_outline();
            view.resize(width, height);
            let before = (view.point, view.top);
            key(&mut view, KeyCode::Char('t'), KeyModifiers::NONE);
            assert_eq!(view.tree_only(), immediate_focus);
            assert!(view.companion().unwrap().shown);
            for exit in [
                KeyCode::Char('t'),
                KeyCode::Enter,
                KeyCode::Char('q'),
                KeyCode::Char('-'),
            ] {
                if !view.companion().unwrap().shown {
                    key(&mut view, KeyCode::Char('t'), KeyModifiers::NONE);
                    assert_eq!(view.tree_only(), immediate_focus);
                }
                if !view.tree_only() {
                    key(&mut view, KeyCode::Char('t'), KeyModifiers::NONE);
                }
                assert!(view.tree_only());
                assert!(!view.handle(Event::Key(KeyEvent::new(exit, KeyModifiers::NONE))));
                assert!(!view.tree_only());
                assert_eq!(
                    view.companion().unwrap().shown,
                    !matches!(exit, KeyCode::Char('q' | '-'))
                );
                assert_eq!((view.point, view.top), before);
            }
            key(&mut view, KeyCode::Char('t'), KeyModifiers::NONE);
            if !view.tree_only() {
                key(&mut view, KeyCode::Char('t'), KeyModifiers::NONE);
            }
            key(&mut view, KeyCode::Down, KeyModifiers::NONE);
            let selected = view.point;
            assert_ne!(selected, before.0);
            key(&mut view, KeyCode::Char('t'), KeyModifiers::NONE);
            assert!(view.companion().unwrap().shown);
            assert!(!view.tree_only());
            assert_eq!(view.point, selected);
            std::fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn source_draw_clips_syntax_tree_chrome_and_search_at_shifted_origin() {
        use super::super::window::{FrameId, FrameLayout, PanelRequest, WindowId};
        let (mut view, path) = open_ready(
            "shifted-window",
            "rs",
            &"fn unique() { let value = 123; }\n".repeat(40),
            None,
        );
        view.resize(40, 10);
        view.wait_until("typed syntax rows", |view| !view.typed_cache.is_empty());
        for tree in [false, true] {
            view.set_tree_only(tree);
            for searching in [false, true] {
                if searching {
                    if tree {
                        view.start_tree_search(false);
                    } else {
                        view.start_search(false);
                    }
                }
                let request = view.frame_layout().panel;
                let mut layout = FrameLayout::in_rect(
                    FrameId(2),
                    WindowId::at(3),
                    canvas::Rect {
                        x: 7,
                        y: 3,
                        width: 40,
                        height: 10,
                    },
                    PanelRequest {
                        active: request.prompt.height > 0,
                        rows: request.candidates.height,
                    },
                    usize::from(tree),
                );
                layout.tree = tree;
                let layout = layout.with_initial_header(view.initial_headerless_end(), view.top);
                let mut frame = Canvas::new(60, 18);
                for y in 0..18 {
                    frame.text(y, 0, &"X".repeat(60), 60);
                }
                view.draw_in(&mut frame, layout, Instant::now()).unwrap();
                for y in 0..18 {
                    let text = frame.row_text(y);
                    assert_eq!(&text[..7], "XXXXXXX");
                    assert!(text.ends_with("XXXXXXXXXXXXX"));
                    if !(3..13).contains(&y) {
                        assert_eq!(text, "X".repeat(60));
                    }
                }
                assert!(frame
                    .row_text(layout.rects.modeline.y)
                    .contains("shifted-window"));
                if searching {
                    assert!(frame.row_text(layout.panel.prompt.y).contains("search"));
                    key(&mut view, KeyCode::Char('g'), KeyModifiers::CONTROL);
                }
            }
        }
        std::fs::remove_file(path).unwrap();
    }

    /// Hovering a link in a source buffer echoes its target as a transient
    /// echo that the echo logger skips.
    #[test]
    fn warm_source_tree_redraw_does_not_allocate() {
        use super::super::ScreenPresenter;
        let source: String = (0..60).map(|i| format!("fn case_{i}() {{}}\n")).collect();
        for width in [100, 54] {
            let (mut view, path) = open_ready("tree-alloc", "rs", &source, None);
            view.resize(width, 30);
            view.set_tree_only(true);
            let mut frame = Canvas::default();
            let mut presenter = ScreenPresenter::default();
            let mut output = Vec::with_capacity(65536);
            let mut sweep = |view: &mut SourceView| {
                for step in 0..40 {
                    view.symbol_tree()
                        .move_point(if step < 20 { 1 } else { -1 });
                    frame.begin_frame(width, 30);
                    view.draw(&mut frame).unwrap();
                    output.clear();
                    presenter.present(&mut output, &mut frame).unwrap();
                }
            };
            sweep(&mut view);
            let (_, count) = crate::alloc_count::count_allocations(|| sweep(&mut view));
            assert_eq!(count, 0, "warm source tree redraw allocated at {width}");
            fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn source_companion_fold_depth_hides_descendants_and_restores_them() {
        use super::super::{
            keymap::Command,
            window::{self, CompanionView},
        };
        let source =
            "fn root() {\n fn child() {\n  fn leaf() {}\n }\n fn sibling() {}\n}\nfn other() {}\n";
        for width in [100, 54] {
            let (mut view, path) = open_ready("tree-depth", "rs", source, None);
            view.resize(width, 30);
            window::focus_companion(&mut view, true, false);
            assert_eq!(view.tree_levels.len(), 5);
            for (command, count) in [
                (Command::FoldLevel(1), 2),
                (Command::FoldMoreLevels, 4),
                (Command::FoldFewerLevels, 2),
                (Command::FoldLevel(0), 5),
            ] {
                view.fold_depth(command);
                window::reflect_contents_point(&mut view);
                assert!(view.tree_focused());
                assert_eq!(view.tree_levels.len(), count);
                for entry in 0..count {
                    let node = view.tree_projection.node(entry).unwrap();
                    assert!(view.visible.row_of(view.outline[node].line).is_some());
                }
            }
            view.set_child_folds(true);
            assert_eq!(view.tree_levels.len(), 4);
            view.set_child_folds(false);
            assert_eq!(view.tree_levels.len(), 5);
            view.set_fold(0, Some(true));
            assert_eq!(view.tree_levels.len(), 2);
            let mut canvas = Canvas::new(width, 30);
            view.draw(&mut canvas).unwrap();
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                for _ in 0..5 {
                    view.draw(&mut canvas).unwrap();
                }
            });
            assert_eq!(allocations, 0);
            fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn child_folds_outside_entries_cover_the_outline_at_both_widths() {
        use super::super::keymap::Command;
        let source = "use std::fmt;\n\nfn first() {\n    fn nested() {\n        let body = 1;\n    }\n}\n\n// gap\n\nfn second() {\n    let other_body = 2;\n}\n\n// trailing\n";
        for width in [100, 54] {
            let (mut view, path) = open_ready("outside-child-folds", "rs", source, Some(1));
            view.resize(width, 30);
            let every: HashSet<_> = view
                .outline
                .iter()
                .enumerate()
                .filter(|(_, symbol)| symbol.end_line > symbol.line)
                .map(|(index, _)| index)
                .collect();
            for line in [1, 8, 9, 10, 14, 15] {
                view.go_to(line);
                assert!(view
                    .current_symbol_index()
                    .is_none_or(|index| view.outline[index].preamble));
                assert!(view.named_input_command(Command::FoldChildren));
                assert_eq!(view.folded, every, "line {line}, width {width}");
                assert!(view.visible.row_of(5).is_none());
                assert!(view.visible.row_of(12).is_none());
                assert!(view.named_input_command(Command::UnfoldChildren));
                assert!(view.folded.is_empty());
                assert!(view.visible.row_of(5).is_some());
                assert!(view.visible.row_of(12).is_some());
            }
            std::fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn named_fold_children_preserves_source_depth_and_zoom_scope_rules() {
        use super::super::keymap::Command;

        let source = "fn root() {\n    fn nested() {\n        fn leaf() {}\n    }\n\
                      fn branch() {\n        let value = 1;\n    }\n}\n\
                      fn top_leaf() {}\n";
        let (mut view, path) = open_ready("fold-children-depth", "rs", source, Some(1));
        let index = |view: &SourceView, label: &str| {
            view.outline
                .iter()
                .position(|symbol| symbol.label == label)
                .unwrap_or_else(|| panic!("missing {label}: {:?}", view.outline))
        };
        let (root, nested, leaf, branch, top_leaf) = (
            index(&view, "fn root"),
            index(&view, "fn nested"),
            index(&view, "fn leaf"),
            index(&view, "fn branch"),
            index(&view, "fn top_leaf"),
        );

        assert!(view.named_input_command(Command::FoldChildren));
        assert!(!view.folded.contains(&root));
        assert!(view.folded.contains(&nested));
        assert!(
            !view.folded.contains(&leaf),
            "single-line symbol is not foldable"
        );
        assert!(view.folded.contains(&branch));
        assert!(!view.folded.contains(&top_leaf));
        assert!(view.named_input_command(Command::UnfoldChildren));
        assert!(view.folded.is_empty());

        let leaf_line = view.buffer.outline[leaf].line;
        view.go_to(leaf_line);
        assert!(view.named_input_command(Command::FoldChildren));
        assert!(view.folded.is_empty());
        assert_eq!(view.echo_message.as_deref(), Some("No nested symbols"));

        let top_leaf_line = view.buffer.outline[top_leaf].line;
        view.go_to(top_leaf_line);
        view.narrow_to_subtree().unwrap();
        assert_eq!(view.zoom, Some(top_leaf));
        assert!(view.named_input_command(Command::FoldChildren));
        assert!(view.folded.is_empty());
        assert_eq!(view.zoom, Some(top_leaf));
        // Opening the narrowed leaf must preserve folds in other entries.
        view.folded.extend([root, nested, branch]);
        assert!(view.named_input_command(Command::UnfoldChildren));
        assert_eq!(view.folded, HashSet::from([root, nested, branch]));
        assert_eq!(view.zoom, Some(top_leaf));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn source_companion_rows_survive_folds_resize_and_hidden_bury() {
        use super::super::navigation::{Buffer, BufferList};
        let source = (0..120)
            .map(|i| format!("fn item_{i}() {{\n let value = {i};\n}}\n"))
            .collect::<String>();
        for width in [100, 54] {
            let (mut view, path) = open_ready("source-companion", "rs", &source, None);
            view.resize(width, 30);
            view.set_tree_only(true);
            view.draw(&mut Canvas::new(width, 30)).unwrap();
            assert_eq!(view.tree_lines.builds, view.tree_rows() * 2);
            assert!(view.tree_lines[100].is_empty());
            let before = view.tree_lines.builds;
            view.set_tree_only(false);
            view.set_fold(0, Some(true));
            view.resize(width - 5, 30);
            assert_eq!(view.tree_lines.builds, before);
            view.tree.cursor = 82;
            view.tree.top = 75;
            let mut buffers = BufferList::default();
            let key = (path.clone(), None);
            buffers.bury(key.clone(), Buffer::Source(Box::new(view)));
            let Buffer::Source(mut view) = buffers.take(&key).unwrap().split().1 else {
                panic!("source buffer");
            };
            assert!(!view.tree_only());
            assert_eq!((view.tree.cursor, view.tree.top), (82, 75));
            assert!(view.folded.contains(&0));
            assert_eq!(view.tree_lines.builds, before);
            // A fold at unchanged width reuses both cached marker variants.
            view.resize(width, 30);
            view.tree.cursor = 0;
            view.tree.top = 0;
            view.set_tree_only(true);
            view.draw(&mut Canvas::new(width, 30)).unwrap();
            assert_eq!(view.tree_lines.builds, before);
            fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn source_tree_rows_follow_folds_theme_and_outline() {
        let (mut view, path) = open_ready(
            "tree-cache",
            "rs",
            "fn outer() {\n fn inner() {}\n}\n",
            None,
        );
        view.set_tree_only(true);
        view.draw(&mut Canvas::new(80, 24)).unwrap();
        assert!(!view.tree_lines[0].contains("▸"));
        view.set_fold(0, Some(true));
        view.draw(&mut Canvas::new(80, 24)).unwrap();
        assert!(view.tree_lines[1].contains("▸"));
        view.set_fold(0, Some(false));
        view.draw(&mut Canvas::new(80, 24)).unwrap();
        assert!(!view.tree_lines[0].contains("▸"));
        view.theme_generation = faces::generation().wrapping_sub(1);
        view.restyle();
        let builds = view.tree_lines.builds;
        view.draw(&mut Canvas::new(80, 24)).unwrap();
        assert_eq!(
            view.tree_lines.builds, builds,
            "the active theme has not changed"
        );
        view.install_outline(prepare_outline(Vec::new(), view.total, view.major_mode));
        view.draw(&mut Canvas::new(80, 24)).unwrap();
        assert!(view.tree_lines.is_empty());
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_hover_echo_in_a_rust_buffer_is_transient_and_stays_out_of_the_log() {
        let (mut view, _path) = open_ready(
            "hover-log",
            "rs",
            "// See [[file:o.org][label]] then x\nfn a() {}\n",
            None,
        );
        view.draw(&mut Canvas::new(80, 24)).unwrap();
        let row = view.visible_links[0].row as u16;
        view.handle(Event::Mouse(MouseEvent {
            kind: MouseEventKind::Moved,
            column: 9,
            row,
            modifiers: KeyModifiers::NONE,
        }));
        view.wait_for_search_work();
        let (text, kind) = view.echo().expect("the hover echoes");
        assert_eq!(text, "file:o.org");
        assert_eq!(kind, EchoKind::Transient);
        let mut log = crate::tui::message_log::MessageLog::default();
        log.note_echo(text, kind);
        assert_eq!(log.entries().count(), 0, "a hover adds nothing to *log*");
        view.set_echo_message("No nested symbols".to_owned());
        let (text, kind) = view.echo().unwrap();
        log.note_echo(text, kind);
        assert_eq!(log.entries().count(), 1);
        view.clear_hover();
        assert_eq!(view.echo_message(), Some("No nested symbols"));
        assert!(view.hovered_link.is_none());
        view.update_hover(MouseEvent {
            kind: MouseEventKind::Moved,
            column: 20,
            row,
            modifiers: KeyModifiers::NONE,
        });
        assert_eq!(view.echo_message(), Some("No nested symbols"));
        view.update_hover(MouseEvent {
            kind: MouseEventKind::Moved,
            column: 9,
            row,
            modifiers: KeyModifiers::NONE,
        });
        view.set_echo_message("Later notice".to_owned());
        view.update_hover(MouseEvent {
            kind: MouseEventKind::Moved,
            column: 20,
            row,
            modifiers: KeyModifiers::NONE,
        });
        assert_eq!(view.echo_message(), None);
    }

    #[test]
    fn preview_worker_emits_only_requested_rows_and_no_idle_full_pass() {
        let source: String = (0..1000).map(|i| format!("fn f{i}() {{}}\n")).collect();
        let (request_tx, request_rx) = mpsc::channel();
        let (result_tx, result_rx) = crate::worker::ui_channel(crate::wake::SOURCE_RESULTS);
        let setup = WorkerSetup {
            #[cfg(test)]
            parsed_lines: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            source: Arc::new(crate::resource::ResourceBytes::new(source.into_bytes())),
            line_starts: None,
            path: PathBuf::from("many.rs"),
            total: 1000,
            delta_rows: None,
            full_eligible: true,
            demand: HighlightDemand::Visible,
            typed_eligible: true,
            highlight: crate::mode::FUNDAMENTAL_MODE.highlight(),
            syntax: SyntaxColours::default(),
        };
        let offsets: Vec<_> = (0..12).collect();
        request_tx
            .send(WorkerInput::Demand(Request {
                epoch: 0,
                chunks: vec![0],
                visible: Some(vec![offsets.clone()]),
                full_pass: false,
                syntax: SyntaxColours::default(),
                context: None,
                notification: crate::wake::NotificationContext::capture()
                    .for_worker(crate::wake::SOURCE_RESULTS),
            }))
            .unwrap();
        let worker = thread::spawn(move || highlight_worker(setup, request_rx, result_tx, None));
        match result_rx.recv_timeout(Duration::from_secs(10)).unwrap() {
            HighlightResult::Chunk {
                chunk,
                visible,
                rows,
                typed,
                ..
            } => {
                assert_eq!(chunk, 0);
                assert_eq!(visible, Some(offsets));
                let rows = rows.unwrap();
                assert!(rows[..12].iter().all(|row| !row.is_empty()));
                assert!(rows[12..].iter().all(String::is_empty));
                assert!(typed.unwrap().row(12).is_none());
            }
            _ => panic!("a preview started a full pass"),
        }
        drop(request_tx);
        worker.join().unwrap();
        assert_eq!(
            std::iter::from_fn(|| result_rx.recv().ok()).count(),
            0,
            "unexpected offscreen work"
        );
    }

    /// Rust source inside one block comment, so rows parsed without the
    /// opening line look like code and exact rows are comment-coloured.
    fn commented_source(lines: usize) -> String {
        let mut source = String::from("/*\n");
        source.extend((1..lines - 1).map(|i| format!("fn f{i}() {{}}\n")));
        source.push_str("*/\n");
        source
    }

    /// The rows of line `line` (1-based) of `source` a viewport-only worker
    /// for `name` sends, in order, each marked approximate or not.
    /// A viewport-demand worker setup for `source` named `name`.
    fn worker_setup(source: &str, name: &str) -> WorkerSetup {
        let total = source.lines().count();
        WorkerSetup {
            #[cfg(test)]
            parsed_lines: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            source: Arc::new(crate::resource::ResourceBytes::new(
                source.as_bytes().to_vec(),
            )),
            line_starts: None,
            path: PathBuf::from(name),
            total,
            delta_rows: None,
            full_eligible: false,
            demand: HighlightDemand::Visible,
            typed_eligible: true,
            highlight: crate::mode::mode_for(Path::new(name)).highlight(),
            syntax: SyntaxColours::default(),
        }
    }

    fn far_rows(name: &str, source: &str, line: usize) -> Vec<(bool, String)> {
        let (request_tx, request_rx) = mpsc::channel();
        let (result_tx, result_rx) = crate::worker::ui_channel(crate::wake::SOURCE_RESULTS);
        let setup = worker_setup(source, name);
        let chunk = (line - 1) / CHUNK;
        let offset = (line - 1) % CHUNK;
        // A tree-sitter mode's exact rows wait for its whole parse, which
        // the outline job makes in a view.
        let mut whole = whole_parse(&setup).map(|colour| {
            let starts = crate::resource::line_starts(source.as_bytes());
            let mut runs = None;
            highlight::parse_whole(
                colour,
                crate::mode::mode_for(Path::new(name)),
                source.as_bytes(),
                &starts,
                None,
                &mut |built| runs = built,
                &WorkerPermit::for_test(),
            )
            .unwrap();
            Arc::new(runs.unwrap())
        });
        request_tx
            .send(WorkerInput::Demand(Request {
                epoch: 0,
                chunks: vec![chunk],
                visible: Some(vec![vec![offset]]),
                full_pass: false,
                syntax: SyntaxColours::default(),
                context: None,
                notification: crate::wake::NotificationContext::capture()
                    .for_worker(crate::wake::SOURCE_RESULTS),
            }))
            .unwrap();
        let worker = thread::spawn(move || highlight_worker(setup, request_rx, result_tx, None));
        let mut received = Vec::new();
        for _ in 0..2 {
            match result_rx.recv_timeout(Duration::from_secs(30)).unwrap() {
                HighlightResult::Chunk {
                    chunk: got,
                    rows,
                    approximate,
                    ..
                } => {
                    assert_eq!(got, chunk);
                    received.push((approximate, rows.unwrap()[offset].clone()));
                }
                HighlightResult::FullComplete(..) => panic!("viewport demand started a full pass"),
            }
            if let Some(runs) = whole.take() {
                request_tx.send(WorkerInput::Colours(Some(runs))).unwrap();
            }
        }
        drop(request_tx);
        worker.join().unwrap();
        assert!(
            received[0].0,
            "the far chunk did not get approximate rows first"
        );
        assert!(
            !received[1].0,
            "exact rows did not follow the approximate ones"
        );
        received
    }

    #[test]
    fn far_rows_arrive_approximate_then_exact() {
        // C has no tree-sitter colouring: syntect's lookback starts inside
        // the comment, so its approximate row is coloured as code.
        let source = commented_source(3000);
        let exact =
            highlight::highlight_lines(source.as_bytes(), Path::new("far.c"), 2900, 2900, false)
                .unwrap()
                .rows;
        let received = far_rows("far.c", &source, 2900);
        assert_eq!(ov_text::strip_ansi(&received[0].1), "fn f2899() {}");
        assert_ne!(
            received[0].1, received[1].1,
            "the comment context changed nothing"
        );
        assert_eq!(received[1].1, exact[0]);
    }

    #[test]
    fn tree_sitter_far_rows_arrive_from_the_window_parse_then_exact() {
        // A comment opened 320 lines above the row closes below it: the
        // window parse grows past its opening, so the approximate row is
        // already comment-coloured, and the exact row replaces it.
        let source = highlight::comment_closing_in_chunk();
        let line = 2820;
        let exact =
            highlight::highlight_lines(source.as_bytes(), Path::new("far.rs"), line, line, false)
                .unwrap()
                .rows;
        let received = far_rows("far.rs", &source, line);
        assert_eq!(ov_text::strip_ansi(&received[0].1), "fn f2819() {}");
        assert_eq!(
            received[0].1, exact[0],
            "the window parse missed the comment"
        );
        assert_eq!(received[1].1, exact[0]);
    }

    #[test]
    fn a_tree_sitter_viewport_gets_only_its_rows_until_it_asks_for_more() {
        // A preview's demand (visible rows, no whole parse coming): the
        // worker answers only the rows asked for, parsing nothing for the
        // rest of the chunk, and a scrolled viewport's new rows later.
        let source: String = (0..600).map(|i| format!("fn item{i}() {{}}\n")).collect();
        let (request_tx, request_rx) = mpsc::channel();
        let (result_tx, result_rx) = crate::worker::ui_channel(crate::wake::SOURCE_RESULTS);
        let setup = worker_setup(&source, "viewport.rs");
        let demand = |rows: std::ops::Range<usize>| {
            WorkerInput::Demand(Request {
                epoch: 0,
                chunks: vec![0],
                visible: Some(vec![rows.collect()]),
                full_pass: false,
                syntax: SyntaxColours::default(),
                context: None,
                notification: crate::wake::NotificationContext::capture()
                    .for_worker(crate::wake::SOURCE_RESULTS),
            })
        };
        request_tx.send(demand(0..20)).unwrap();
        let worker = thread::spawn(move || highlight_worker(setup, request_rx, result_tx, None));
        let next = || match result_rx.recv_timeout(Duration::from_secs(30)).unwrap() {
            HighlightResult::Chunk {
                chunk,
                visible,
                rows,
                approximate,
                ..
            } => (chunk, visible, rows.unwrap(), approximate),
            HighlightResult::FullComplete(..) => panic!("a preview started a full pass"),
        };
        let (chunk, visible, rows, approximate) = next();
        assert_eq!((chunk, approximate), (0, true));
        assert_eq!(visible, Some((0..20).collect()));
        assert!(rows[..20].iter().all(|row| row.contains("\x1b[")));
        assert!(rows[20..].iter().all(String::is_empty));
        assert!(
            result_rx.recv_timeout(Duration::from_millis(200)).is_err(),
            "rows nobody asked for"
        );
        // The same rows again cost nothing; scrolled rows come alone.
        request_tx.send(demand(0..20)).unwrap();
        request_tx.send(demand(10..30)).unwrap();
        let (_, visible, scrolled, _) = next();
        assert_eq!(visible, Some((10..30).collect()));
        assert_eq!(scrolled[10..20], rows[10..20]);
        assert!(scrolled[20..30].iter().all(|row| row.contains("\x1b[")));
        drop(request_tx);
        worker.join().unwrap();
    }

    #[test]
    fn approximate_rows_draw_but_stay_requested_until_exact_rows() {
        let source: String = (0..600).map(|i| format!("fn item{i}() {{}}\n")).collect();
        let (mut view, path) = open_ready("approximate-rows", "rs", &source, None);
        // The whole parse's exact rows replace approximate ones; chunk 2 is
        // made uncached so the scripted results below are its first.
        view.wait_until("exact rows", |view| view.row_exact(1));
        view.cache.remove(&2);
        view.partial.remove(&2);
        let (send, receive) = crate::worker::ui_channel(crate::wake::SOURCE_RESULTS);
        view.result = receive;
        let epoch = view.highlight_epoch;
        let theme = view.worker_setup.syntax;
        let result =
            |chunk, text: &str, visible: Option<Vec<usize>>, approximate| HighlightResult::Chunk {
                epoch,
                chunk,
                visible,
                rows: Ok(Arc::new(vec![text.to_owned(); CHUNK])),
                typed: None,
                syntax: theme,
                approximate,
            };
        let line = 2 * CHUNK + 1;
        view.pending.insert(2);
        let paint = view.paint_revision;
        send.send(result(2, "approximate", None, true)).unwrap();
        view.source_dirty |= SOURCE_RESULTS_DIRTY;
        view.poll();
        assert_eq!(view.paint_revision, paint, "offscreen approximate rows");
        assert!(view.row_styled(line), "approximate rows are drawable");
        assert!(!view.row_exact(line));
        assert!(view.pending.contains(&2), "exact rows are still requested");
        assert!(view.waiting());

        send.send(result(2, "exact", Some(vec![0]), false)).unwrap();
        view.source_dirty |= SOURCE_RESULTS_DIRTY;
        view.poll();
        assert_eq!(view.paint_revision, paint, "offscreen exact replacement");
        assert!(view.approximate.is_empty());
        assert!(view.row_exact(line));
        assert!(
            !view.row_styled(line + 1),
            "uncovered approximate rows reset"
        );
        assert_eq!(view.cache[&2][0], "exact");

        send.send(result(2, "late", None, true)).unwrap();
        view.source_dirty |= SOURCE_RESULTS_DIRTY;
        view.poll();
        assert_eq!(
            view.cache[&2][0], "exact",
            "approximate rows replaced exact ones"
        );
        assert!(view.approximate.is_empty());

        send.send(result(3, "approximate", None, true)).unwrap();
        view.source_dirty |= SOURCE_RESULTS_DIRTY;
        view.poll();
        assert!(view.approximate.contains(&3));
        drop(send);
        view.source_dirty |= SOURCE_RESULTS_DIRTY;
        view.poll();
        assert!(
            view.approximate.is_empty(),
            "a stopped worker leaves nothing requested"
        );
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_far_first_view_replaces_approximate_rows_with_exact_ones() {
        let source = commented_source(3000);
        let exact =
            highlight::highlight_lines(source.as_bytes(), Path::new("far.rs"), 2900, 2900, false)
                .unwrap()
                .rows;
        let (mut view, path) = open_ready("far-approximate", "rs", &source, Some(2900));
        view.wait_for_first_viewport(&WorkerPermit::for_test())
            .unwrap();
        view.wait_until("exact rows", |view| {
            view.approximate.is_empty() && !view.waiting()
        });
        let chunk = 2899 / CHUNK;
        assert_eq!(view.cache[&chunk][2899 % CHUNK], exact[0]);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn preview_partial_cache_expands_and_acceptance_restores_full_highlighting() {
        use buffer::{PickerPanel, StyledRows};
        // Syntect's exact visible rows: Emacs Lisp has the full pass too.
        let source: String = (0..400)
            .map(|i| format!("(defun item{i} () nil)\n"))
            .collect();
        let path =
            std::env::temp_dir().join(format!("ov-preview-demand-{}.el", std::process::id()));
        fs::write(&path, &source).unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: None,
            search: None,
            column: None,
        };
        let mut view = SourceView::open_in_window(
            &link,
            crate::mode::mode_for(&path),
            100,
            30,
            Some(buffer::PickerRows {
                contents_only: true,
                rows: 15,
                current_line: false,
            }),
        )
        .unwrap();
        assert!(
            !view.request.outline_started(),
            "preview deferred its outline"
        );
        assert!(
            !view.request.outline_started(),
            "no outline worker during preview"
        );
        view.wait_until("preview rows", |view| view.first_viewport_ready());
        assert!(!view.outline_ready);
        assert!(view.outline.is_empty());
        assert_eq!(view.tree_lines.builds, 0);
        let height = view.viewport();
        assert!(!view.full_pending);
        assert!(!view.fully_cached);
        assert_eq!(view.cache.len(), 1);
        assert_eq!(
            view.partial[&0].iter().filter(|ready| **ready).count(),
            height
        );
        assert!(!view.row_styled(height + 1));
        view.set_picker(Some(buffer::PickerRows {
            contents_only: true,
            rows: 10,
            current_line: false,
        }));
        view.wait_until("expanded preview rows", |view| view.first_viewport_ready());
        assert_eq!(
            view.partial[&0].iter().filter(|ready| **ready).count(),
            view.viewport()
        );
        assert!(view.visible_rows_styled());
        let mut frame = Canvas::new(100, 30);
        view.draw(&mut frame).unwrap();
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..10 {
                assert!(view.visible_rows_styled());
                view.draw(&mut frame).unwrap();
            }
        });
        assert_eq!(allocations, 0, "warm preview redraw allocated");
        // Moving past this preview joins it for the kept-candidate cache.
        let (rest, parts) = super::super::navigation::PreviewedBuffer::split(
            (path.clone(), None),
            super::super::buffer_store::Provider::provisional(
                (path.clone(), None).into(),
                super::super::navigation::Buffer::Source(Box::new(view)),
            ),
        );
        let (_, candidate) = rest
            .join(parts)
            .unwrap_or_else(|_| panic!("matching preview parts"));
        let super::super::navigation::Buffer::Source(candidate) = candidate.split().1 else {
            panic!("source preview changed provider");
        };
        view = *candidate;
        assert!(!view.request.outline_started());
        assert!(
            !view.request.outline_started(),
            "kept preview must not start outline work"
        );
        view.set_picker(None);
        assert!(view.request.outline_started());
        assert!(view.request.outline_started());
        view.wait_for_outline();
        assert!(!view.outline.is_empty());
        view.wait_until("accepted full cache", |view| view.fully_cached);
        assert!(view.partial.is_empty());
        assert!(view.row_styled(400));
        view.suspend_highlighting();
        view.set_picker(Some(buffer::PickerRows {
            contents_only: true,
            rows: 15,
            current_line: false,
        }));
        view.resume_highlighting();
        view.wait_until("buried preview rows", |view| view.first_viewport_ready());
        assert!(!view.full_pending);
        assert_eq!(
            view.partial[&0].iter().filter(|ready| **ready).count(),
            view.viewport()
        );
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_tree_sitter_preview_parses_whole_only_once_accepted() {
        use buffer::PickerPanel;
        let source: String = (0..400).map(|i| format!("fn item{i}() {{}}\n")).collect();
        let path = std::env::temp_dir().join(format!("ov-preview-whole-{}.rs", std::process::id()));
        fs::write(&path, &source).unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: None,
            search: None,
            column: None,
        };
        let mut view = SourceView::open_in_window(
            &link,
            crate::mode::mode_for(&path),
            100,
            30,
            Some(buffer::PickerRows {
                contents_only: true,
                rows: 15,
                current_line: false,
            }),
        )
        .unwrap();
        assert!(!view.request.outline_started(), "a preview parsed whole");
        view.wait_until("preview rows", |view| view.first_viewport_ready());
        assert!(
            view.approximate.contains(&0),
            "preview rows were not provisional"
        );
        assert!(!view.row_exact(1));
        view.set_picker(None);
        assert!(view.request.outline_started());
        view.wait_for_outline();
        assert!(!view.outline.is_empty());
        view.wait_until("accepted full cache", |view| view.fully_cached);
        assert!(view.approximate.is_empty());
        assert!(view.row_exact(1) && view.row_exact(400));
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_preview_projects_only_its_viewport_until_accepted() {
        use buffer::PickerPanel;
        // Wrapped comment lines; one file below and one above the size at
        // which an open reflows on a worker.
        for (lines, name) in [(400, "small"), (3000, "large")] {
            let source: String = (0..lines)
                .map(|i| format!("// line {i:04} {}\n", "word ".repeat(20)))
                .collect();
            let path = std::env::temp_dir().join(format!(
                "ov-preview-window-{name}-{}.rs",
                std::process::id()
            ));
            fs::write(&path, &source).unwrap();
            let link = FileLink {
                path: path.clone(),
                revision: None,
                line: None,
                search: None,
                column: None,
            };
            for width in [100, 54] {
                let mut view = SourceView::open_in_window(
                    &link,
                    crate::mode::mode_for(&path),
                    width,
                    30,
                    Some(buffer::PickerRows {
                        contents_only: true,
                        rows: 10,
                        current_line: false,
                    }),
                )
                .unwrap();
                // Only lines around the viewport are laid out, with no
                // complete projection on any thread.
                let window = view.projection_window.clone().expect("windowed preview");
                assert!(view.projection_job.is_none(), "{name} {width}");
                assert!(window.len() < 4 * view.viewport(), "{window:?}");
                view.wait_until("preview rows", |view| view.first_viewport_ready());
                assert!(view.projection_job.is_none());
                let mut canvas = Canvas::new(width, 30);
                view.draw(&mut canvas).unwrap();
                let windowed = canvas.text_rows();
                assert!(
                    windowed.iter().any(|row| row.contains("// line 0000 word")),
                    "{windowed:#?}"
                );
                // The same preview with every line projected draws the same text.
                let key = projection::Key {
                    width: view.projection_request_width,
                    theme: faces::generation(),
                    wrapped: view.projection_wrapped,
                    options: view.projection_options,
                };
                view.prepare_complete_projection(key);
                view.wait_until("complete projection", |view| {
                    view.projection_job.is_none() && view.projection_window.is_none()
                });
                view.wait_until("complete rows", |view| view.first_viewport_ready());
                let mut canvas = Canvas::new(width, 30);
                view.draw(&mut canvas).unwrap();
                assert_eq!(canvas.text_rows(), windowed, "{name} {width}");

                // A fresh preview scrolled past its window lays out a new
                // window there, still without a complete projection.
                let mut view = SourceView::open_in_window(
                    &link,
                    crate::mode::mode_for(&path),
                    width,
                    30,
                    Some(buffer::PickerRows {
                        contents_only: true,
                        rows: 10,
                        current_line: false,
                    }),
                )
                .unwrap();
                view.top = lines / 2;
                let mut canvas = Canvas::new(width, 30);
                view.draw(&mut canvas).unwrap();
                let moved = view.projection_window.clone().expect("moved window");
                assert!(moved.start > window.end, "{moved:?} after {window:?}");
                assert!(view.projection_job.is_none());
                assert!(view.projection_covers_viewport());
                // Leaving the picker projects every line.
                view.set_picker(None);
                view.wait_until("accepted projection", |view| {
                    view.projection_job.is_none() && view.projection_window.is_none()
                });
                assert_eq!(view.projection_counts.len(), lines);
            }
            fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn ordinary_source_returns_keep_prefetch_without_restarting_the_full_pass() {
        use super::super::buffer::PickerPanel;
        use std::sync::atomic::Ordering;
        let source: String = (0..600)
            .map(|row| format!("fn item_{row:03}() {{}}\n"))
            .collect();
        for width in [100, 54] {
            let (mut view, path) = open_ready(
                &format!("ordinary-return-demand-{width}"),
                "rs",
                &source,
                None,
            );
            view.resize(width, 24);
            view.wait_until("initial full syntax cache", |view| view.fully_cached);
            assert_eq!(view.worker_setup.demand, HighlightDemand::FullCache);
            let worker = view.highlight_worker_token();
            let parsed = view.worker_setup.parsed_lines.clone();
            for _ in 0..3 {
                // The viewport stays in chunk zero, while its existing bounded
                // ahead prefetch reaches chunk one.
                let top = CHUNK - view.viewport() - 4;
                view.go_to(top + 1);
                view.top = top;
                view.suspend_highlighting();
                assert!(view.cache.is_empty());
                let before = parsed.load(Ordering::Relaxed);
                assert!(view.resume_highlighting());
                assert_eq!(view.worker_setup.demand, HighlightDemand::Nearby);
                assert!(!view.full_pending);
                // Placement can repeat this call without an actual preview
                // acceptance; it must preserve the resumed demand policy.
                view.set_picker(None);
                assert_eq!(view.worker_setup.demand, HighlightDemand::Nearby);
                view.wait_until("returned visible and nearby rows", |view| {
                    view.pending.is_empty() && view.first_viewport_ready()
                });
                assert!(view.cache.contains_key(&0));
                assert!(view.cache.contains_key(&1), "ahead prefetch is retained");
                assert_eq!(view.cache.len(), 2, "offscreen file tail stays unrequested");
                assert!(!view.fully_cached && !view.full_pending);
                assert!(parsed.load(Ordering::Relaxed) - before <= 3 * CHUNK);
                assert_eq!(worker.strong_count(), 2, "the same parked worker resumes");
                let (_, allocations) = crate::alloc_count::count_allocations(|| {
                    for _ in 0..100 {
                        view.request_visible();
                        view.poll();
                    }
                });
                assert_eq!(allocations, 0, "warm nearby demand and idle polling");
            }
            let themes = syntax_themes();
            faces::activate(&[&themes.themes["nord"]]);
            assert!(view.restyle());
            assert_eq!(view.worker_setup.demand, HighlightDemand::Nearby);
            assert!(!view.full_pending);
            view.wait_until("returned rows in the new theme", |view| {
                view.pending.is_empty() && view.first_viewport_ready()
            });
            faces::activate(&[]);
            assert!(view.restyle());
            assert_eq!(view.worker_setup.demand, HighlightDemand::Nearby);
            assert!(!view.full_pending);
            view.wait_until("returned rows in the default theme", |view| {
                view.pending.is_empty() && view.first_viewport_ready()
            });
            view.set_picker(Some(buffer::PickerRows {
                contents_only: true,
                rows: 15,
                current_line: false,
            }));
            assert_eq!(view.worker_setup.demand, HighlightDemand::Visible);
            let attached = view.attached_view(width, 24);
            assert_eq!(attached.worker_setup.demand, HighlightDemand::FullCache);
            drop(attached);
            view.suspend_highlighting();
            assert_eq!(view.worker_setup.demand, HighlightDemand::Visible);
            view.set_picker(None);
            assert_eq!(view.worker_setup.demand, HighlightDemand::FullCache);
            assert!(view.resume_highlighting());
            assert_eq!(view.worker_setup.demand, HighlightDemand::FullCache);
            view.wait_until("explicit preview acceptance warms the full cache", |view| {
                view.fully_cached
            });
            fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn buried_distant_previews_reuse_checkpoints_on_the_same_parked_worker() {
        use std::sync::atomic::Ordering;
        // Syntect's checkpoints: Emacs Lisp, as Rust has no syntect parse.
        let source = (0..6000)
            .map(|i| format!(";; row {i:0128}\n"))
            .collect::<String>();
        let (mut view, path) = open_ready("parked-checkpoints", "el", &source, None);
        assert!(!view.worker_setup.full_eligible);
        view.jump_to(5000);
        // Approximate rows come first; the checkpoints belong to the exact pass.
        view.wait_until("distant rows", |view| {
            view.first_viewport_ready() && view.approximate.is_empty()
        });
        let parsed = Arc::clone(&view.worker_setup.parsed_lines);
        let worker = view.highlight_worker_token();
        let before = parsed.load(Ordering::Relaxed);
        assert!(before >= 5000);
        let themes = syntax_themes();
        for theme in [None, themes.themes["nord"].settings.syntax_theme] {
            view.suspend_highlighting();
            view.worker_setup.syntax = SyntaxColours {
                theme,
                ..SyntaxColours::default()
            };
            assert!(view.cache.is_empty());
            assert!(view.typed_cache.is_empty());
            assert_eq!(worker.strong_count(), 2, "buffer retains its parked worker");
            buffer::PickerPanel::set_picker(
                &mut view,
                Some(buffer::PickerRows {
                    rows: 15,
                    contents_only: true,
                    current_line: false,
                }),
            );
            view.resume_highlighting();
            view.wait_until("reused distant preview", |view| {
                view.first_viewport_ready() && view.approximate.is_empty()
            });
            assert!(!view.full_pending);
        }
        assert!(
            parsed.load(Ordering::Relaxed) - before <= 4 * CHUNK,
            "returning previews must parse nearby context, not the preceding 5000 lines"
        );
        drop(view);
        let deadline = Instant::now() + Duration::from_secs(10);
        while worker.strong_count() != 0 {
            assert!(
                Instant::now() < deadline,
                "dropping the buffer must release the worker"
            );
            thread::yield_now();
        }
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn burial_discards_queued_rows_and_full_pass_completion() {
        let (mut view, path) = open_ready("burial-results", "rs", "fn first() {}\n", None);
        let (send, receive) = crate::worker::ui_channel(crate::wake::SOURCE_RESULTS);
        view.result = receive;
        send.send(HighlightResult::Chunk {
            epoch: view.highlight_epoch,
            chunk: 0,
            visible: None,
            rows: Ok(Arc::new(vec!["old row".to_owned()])),
            typed: None,
            syntax: view.worker_setup.syntax,
            approximate: false,
        })
        .unwrap();
        send.send(HighlightResult::FullComplete(
            Ok(()),
            view.worker_setup.syntax,
            view.highlight_epoch,
        ))
        .unwrap();
        view.suspend_highlighting();
        view.full_pending = true;
        view.poll();
        assert!(view.cache.is_empty());
        assert!(
            view.full_pending,
            "an old completion cannot finish a new pass"
        );
        assert!(view.error.is_none());
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_failed_full_pass_reports_once_and_goes_quiet() {
        let source: String = (0..1000).map(|i| format!("fn f{i}() {{}}\n")).collect();
        let (request_tx, request_rx) = mpsc::channel();
        let (result_tx, result_rx) = crate::worker::ui_channel(crate::wake::SOURCE_RESULTS);
        let setup = WorkerSetup {
            #[cfg(test)]
            parsed_lines: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            source: Arc::new(crate::resource::ResourceBytes::new(source.into_bytes())),
            line_starts: None,
            path: PathBuf::from("many.rs"),
            total: 1000,
            delta_rows: None,
            full_eligible: true,
            demand: HighlightDemand::FullCache,
            typed_eligible: true,
            highlight: crate::mode::FUNDAMENTAL_MODE.highlight(),
            syntax: SyntaxColours::default(),
        };
        request_tx
            .send(WorkerInput::Demand(Request {
                epoch: 0,
                chunks: vec![0],
                visible: None,
                full_pass: true,
                syntax: SyntaxColours::default(),
                context: None,
                notification: crate::wake::NotificationContext::capture()
                    .for_worker(crate::wake::SOURCE_RESULTS),
            }))
            .unwrap();
        let worker = thread::spawn(move || {
            highlight::FAIL_AT_CHUNK.with(|chunk| chunk.set(Some(3)));
            highlight_worker(setup, request_rx, result_tx, None);
        });
        let mut messages = 0;
        let mut complete = None;
        while complete.is_none() {
            match result_rx.recv().unwrap() {
                HighlightResult::Chunk { .. } => messages += 1,
                HighlightResult::FullComplete(result, _, _) => complete = Some(result),
            }
            assert!(messages < 20, "the worker keeps resending a failed chunk");
        }
        assert!(complete.unwrap().is_err());
        // Nothing more arrives until the view asks again.
        assert!(result_rx.recv_timeout(Duration::from_millis(200)).is_err());
        request_tx
            .send(WorkerInput::Demand(Request {
                epoch: 0,
                chunks: vec![6, 1],
                visible: None,
                full_pass: true,
                syntax: SyntaxColours::default(),
                context: None,
                notification: crate::wake::NotificationContext::capture()
                    .for_worker(crate::wake::SOURCE_RESULTS),
            }))
            .unwrap();
        let mut answered = Vec::new();
        while answered.len() < 2 {
            if let HighlightResult::Chunk { chunk, .. } = result_rx.recv().unwrap() {
                answered.push(chunk);
            }
        }
        answered.sort_unstable();
        assert_eq!(answered, [1, 6]);
        assert!(result_rx.recv_timeout(Duration::from_millis(200)).is_err());
        drop(request_tx);
        worker.join().unwrap();
    }

    #[test]
    fn leaving_the_symbol_tree_drops_its_search() {
        let path = std::env::temp_dir()
            .join(format!("ov-source-mode-{}", std::process::id()))
            .with_extension("rs");
        std::fs::write(&path, "fn first() {}\nfn second() {}\n").unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: None,
            search: None,
            column: None,
        };
        let mut view = SourceView::open(&link, 80, 12).unwrap();
        assert!(matches!(view.mode, SourceMode::Source));
        view.set_tree_only(true);
        view.start_tree_search(false);
        assert!(view.tree_search().is_some());
        // A header click leaves the tree while its search is open.
        view.set_tree_only(false);
        assert!(matches!(view.mode, SourceMode::Source));
        view.set_tree_only(true);
        assert!(view.tree_search().is_none());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn partial_peer_demand_keeps_typed_rows_for_both_source_windows() {
        let source = (0..128)
            .map(|i| format!("fn symbol_{i}() {{ let value = {i}; }}\n"))
            .collect::<String>();
        let path = std::env::temp_dir().join(format!("ov-partial-peer-{}.rs", std::process::id()));
        fs::write(&path, source).unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: None,
            search: None,
            column: None,
        };
        let picker = Some(buffer::PickerRows {
            current_line: true,
            rows: 0,
            contents_only: true,
        });
        let mut first =
            SourceView::open_in_window(&link, &crate::mode::RUST_MODE, 80, 8, picker).unwrap();
        first.wait_until("first partial syntax", |view| view.first_viewport_ready());
        assert!(first.typed_cache[&0].row(0).is_some());
        let (request_tx, result_rx) = first.buffer.service.attach();
        let mut second = SourceView::new_window(
            SourceWindowStart {
                buffer: first.buffer.clone(),
                point: 70,
                worker_setup: first.worker_setup.clone(),
                request_tx,
                result_rx,
                notice: None,
                worker_token: first.worker_token.clone(),
            },
            54,
            8,
            picker,
            None,
        );
        second.project_rows(second.frame_layout().rects.body.width);
        second.place_source_jump();
        second.request_visible();
        second.wait_until("second partial syntax", |view| view.first_viewport_ready());
        first.poll();
        assert!(!first.fully_cached && !second.fully_cached);
        for view in [&first, &second] {
            assert!(view.typed_cache[&0].row(0).is_some());
            assert!(view.typed_cache[&0].row(69).is_some());
        }
        drop(first);
        drop(second);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn managed_source_peer_preserves_facade_after_provider_eviction() {
        use crate::tui::navigation::{Buffer, Follow, Leave, Navigation, Opened};
        use crate::tui::window::{FrameId, WindowId, WindowRef};
        let source = "fn alpha() {\n    let first = 1;\n}\nfn beta() {\n    let needle = 2;\n}\nfn gamma() {\n    let last = 3;\n}\n";
        let (first, path) = open_ready("managed-peer-eviction", "rs", source, None);
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: None,
            search: None,
            column: None,
        };
        // Equal resource/mode does not identify the buffer's service, folds or marks.
        let independent = SourceView::from_resource(
            &link,
            &crate::mode::RUST_MODE,
            100,
            30,
            None,
            first.buffer.resource.clone(),
        )
        .unwrap();
        assert!(!first.buffer.shares_authorities(&independent.buffer));
        drop(independent);
        let mut nav = Navigation::new(
            crate::tui::App::new("", &path, 100, 30),
            None,
            false,
            path.clone(),
        );
        nav.switch_buffer(
            (path.clone(), None),
            Buffer::Source(Box::new(first)),
            Leave::FORWARD,
        );
        let old_runtime = nav.primary.runtime.unwrap();
        let reference = WindowRef {
            frame: FrameId(0),
            window: WindowId::at(2),
        };
        nav.attach_window(reference, 54, 12).unwrap();
        let peer = nav.attached_window_mut(reference).unwrap();
        let Buffer::Source(view) = &mut peer.view else {
            panic!("source peer");
        };
        let beta = view
            .outline
            .iter()
            .position(|symbol| symbol.name == "beta")
            .unwrap();
        view.zoom = Some(beta);
        view.rebuild_visibility(0);
        view.restore_external_mark(SourceMark {
            exact: None,
            line: 5,
            column: 9,
            screen_offset: 1,
        });
        view.tree.shown = true;
        view.tree.cursor = view.tree_projection.entry(beta);
        view.start_search(false);
        view.search_mut().unwrap().query = "needle".to_owned();
        view.refresh_search();
        view.wait_for_search_work();
        let state = view.view_state();
        let point = view.mark();
        let tree = (
            view.tree.cursor,
            view.tree.top,
            view.tree.shown,
            view.tree.origin.clone(),
        );
        let other = path.with_extension("org");
        fs::write(&other, "* Other\nbody\n").unwrap();
        let other_app = crate::tui::App::new("* Other\nbody\n", &other, 100, 30);
        let other_document = other_app.buffer.prepared_document().clone();
        nav.switch_buffer(
            (other.clone(), None),
            Buffer::Document(Box::new(crate::tui::navigation::DocumentBuffer::new(
                other_app,
                other_document,
            ))),
            Leave::FORWARD,
        );
        drop(nav.buffers.take(&(path.clone(), None)));
        assert!(nav.store.validate(old_runtime).is_err());
        let Follow::Open(job) = nav.follow_source_link(link, 100, 30).unwrap() else {
            panic!("evicted source must prepare its surviving interpretation");
        };
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let opened = loop {
            if let Some(result) = job.poll() {
                break result.unwrap();
            }
            assert!(
                std::time::Instant::now() < deadline,
                "source resume completed"
            );
            std::thread::yield_now();
        };
        let Opened::Source(provider) = opened else {
            panic!("source result");
        };
        nav.finish_source_open(provider);
        assert_ne!(nav.primary.runtime.unwrap(), old_runtime);
        assert!(nav.store.validate(old_runtime).is_err());
        assert!(nav.source_view.as_ref().unwrap().zoom.is_none());
        let new_runtime = nav.primary.runtime;
        let peer = nav.attached_window_mut(reference).unwrap();
        assert_eq!(peer.state.runtime, new_runtime);
        let Buffer::Source(view) = &peer.view else {
            panic!("surviving source peer");
        };
        assert_eq!(view.view_state(), state);
        assert_eq!(view.mark(), point);
        assert_eq!(view.search().unwrap().query, "needle");
        assert_eq!(
            (
                view.tree.cursor,
                view.tree.top,
                view.tree.shown,
                view.tree.origin.clone()
            ),
            tree
        );
        drop(nav);
        fs::remove_file(path).unwrap();
        fs::remove_file(other).unwrap();
    }

    #[test]
    fn managed_source_peer_retains_its_mode_view_and_rebases_reload_window_state() {
        use crate::tui::navigation::{Buffer, Leave, Navigation, Opened, Return, Visit};
        use crate::tui::window::{FrameId, WindowId, WindowRef};
        let source = "fn alpha() {\n    let first = 1;\n}\nfn beta() {\n    let needle = 2;\n}\nfn gamma() {\n    let last = 3;\n}\n";
        let (first, path) = open_ready("managed-peer-state", "rs", source, None);
        let mut nav = Navigation::new(
            crate::tui::App::new("", &path, 100, 30),
            None,
            false,
            path.clone(),
        );
        nav.switch_buffer(
            (path.clone(), None),
            Buffer::Source(Box::new(first)),
            Leave::FORWARD,
        );
        let reference = WindowRef {
            frame: FrameId(0),
            window: WindowId::at(2),
        };
        nav.attach_window(reference, 54, 12).unwrap();
        let peer = nav.attached_window_mut(reference).unwrap();
        let Buffer::Source(view) = &mut peer.view else {
            panic!("source peer");
        };
        let beta = view
            .outline
            .iter()
            .position(|symbol| symbol.name == "beta")
            .unwrap();
        view.zoom = Some(beta);
        view.rebuild_visibility(0);
        view.restore_external_mark(SourceMark {
            exact: None,
            line: 5,
            column: 9,
            screen_offset: 1,
        });
        view.tree.shown = true;
        view.tree.cursor = view.tree_projection.entry(beta);
        view.start_search(false);
        view.search_mut().unwrap().query = "needle".to_owned();
        view.refresh_search();
        view.wait_for_search_work();
        let state = view.view_state();
        let point = view.mark();
        let tree = (
            view.tree.cursor,
            view.tree.top,
            view.tree.shown,
            view.tree.origin.clone(),
        );
        for _ in 0..2 {
            let visit = nav.toggle_fundamental_mode(100, 30);
            if let Visit::Pending(pending) = visit {
                let Opened::Source(view) = pending.job.wait_result().unwrap() else {
                    panic!("source mode result");
                };
                nav.finish_visit(Return::ModeToggle, view);
            }
        }
        assert!(nav.source_view.as_ref().unwrap().zoom.is_none());
        let peer = nav.attached_window_mut(reference).unwrap();
        let Buffer::Source(view) = &mut peer.view else {
            panic!("restored source peer");
        };
        assert_eq!(view.view_state(), state);
        assert_eq!(view.mark(), point);
        assert_eq!(view.search().unwrap().query, "needle");
        assert_eq!(
            (
                view.tree.cursor,
                view.tree.top,
                view.tree.shown,
                view.tree.origin.clone()
            ),
            tree
        );
        // A peer publishes a fold immediately before the primary captures its
        // reload state. Primary's local snapshot has not yet refreshed.
        view.handle(Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)));
        view.wait_for_search_work();
        let gamma = view
            .outline
            .iter()
            .position(|symbol| symbol.name == "gamma")
            .unwrap();
        view.set_fold(gamma, Some(true));
        let reload_point = view.mark();
        assert!(!nav.source_view.as_ref().unwrap().folded.contains(&gamma));
        fs::write(&path, format!("// inserted\n{source}")).unwrap();
        let Some(Visit::Pending(pending)) = nav.reload(100, 30) else {
            panic!("reload");
        };
        let opened = pending.job.wait_result().unwrap();
        assert!(nav.finish_reload(*pending.reload.unwrap(), opened));
        let visibility = nav.source_view.as_ref().unwrap().buffer.visibility.clone();
        let marks = nav.source_view.as_ref().unwrap().marks.clone();
        let peer = nav.attached_window_mut(reference).unwrap();
        let Buffer::Source(view) = &mut peer.view else {
            panic!("reloaded source peer");
        };
        assert_eq!(view.mark().line, reload_point.line + 1);
        assert_eq!(view.mark().column, reload_point.column);
        let beta = view
            .outline
            .iter()
            .position(|symbol| symbol.name == "beta")
            .unwrap();
        let gamma = view
            .outline
            .iter()
            .position(|symbol| symbol.name == "gamma")
            .unwrap();
        assert_eq!(view.zoom, Some(beta));
        assert!(view.search().is_none());
        assert!(view.tree.shown);
        assert!(view.folded.contains(&gamma));
        assert!(Arc::ptr_eq(&view.buffer.visibility, &visibility));
        assert_eq!(view.marks, marks);
        drop(nav);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn attached_source_windows_share_worker_facts_but_keep_demand_and_projection() {
        let source: String = (0..600)
            .map(|i| format!("fn symbol_{i}() {{ let value = {i}; }}\n"))
            .collect();
        let (mut first, path) = open_ready("shared-worker", "rs", &source, None);
        first.wait_until("shared outline", |view| view.outline_ready);
        first.wait_until("shared full-cache readiness", |view| view.fully_cached);
        let mut second = first.attached_view(54, 12);
        assert!(Arc::ptr_eq(&first.buffer.resource, &second.buffer.resource));
        assert!(Arc::ptr_eq(&first.buffer.outline, &second.buffer.outline));
        assert!(Arc::ptr_eq(&first.worker_token, &second.worker_token));
        second.wait_until("shared cached readiness", |view| {
            view.first_viewport_ready()
        });
        assert!(Arc::ptr_eq(&first.cache[&0], &second.cache[&0]));
        second.wait_until("attached complete-cache replay", |view| view.fully_cached);
        assert!(second.error.is_none());
        assert_eq!(second.cache.len(), first.cache.len());
        second.land_on_link(500, None, None);
        // Either view can ingest; delivery/readiness belongs to the service.
        first.poll();
        second.wait_until("second independent demand", |view| {
            view.first_viewport_ready()
        });
        assert_eq!(second.point, 500);
        assert_ne!(first.point, second.point);
        assert_ne!(first.width, second.width);
        first.wait_until("first independent demand", |view| {
            view.first_viewport_ready()
        });
        let first_point = first.point;
        first.suspend_highlighting();
        second.land_on_link(300, None, None);
        second.wait_until("surviving active demand", |view| {
            view.first_viewport_ready()
        });
        assert_eq!(second.point, 300);
        assert_eq!(first.point, first_point);
        first.resume_highlighting();
        first.wait_until("resumed own epoch", |view| view.first_viewport_ready());
        assert_eq!(first.point, first_point);
        drop(first);
        second.land_on_link(550, None, None);
        second.wait_until("surviving window", |view| view.first_viewport_ready());
        assert_eq!(second.point, 550);
        drop(second);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn attached_source_folds_merge_stale_edits_without_sharing_zoom() {
        let source = "fn alpha() {\n    let a = 1;\n}\nfn beta() {\n    let b = 2;\n}\n";
        let (mut first, path) = open_ready("shared-source-folds", "rs", source, None);
        first.wait_until("shared source symbols", |view| view.outline_ready);
        let mut stale = first.attached_view(54, 12);
        let alpha = first
            .buffer
            .outline
            .iter()
            .position(|s| s.label.contains("alpha"))
            .unwrap();
        let beta = first
            .buffer
            .outline
            .iter()
            .position(|s| s.label.contains("beta"))
            .unwrap();
        first.set_fold(alpha, Some(true));
        // A different edit before refreshing must not erase the first fold.
        stale.folded.insert(beta);
        stale.rebuild_visibility(0);
        first.refresh_buffer_state();
        assert!(first.folded.contains(&alpha));
        assert!(first.folded.contains(&beta));
        assert_eq!(first.folded, stale.folded);
        assert!(first.visible.row_of(2).is_none());
        assert!(stale.visible.row_of(5).is_none());
        stale.zoom = Some(beta);
        stale.rebuild_visibility(0);
        assert!(first.zoom.is_none());
        assert_eq!(stale.zoom, Some(beta));
        drop(first);
        stale.set_fold(beta, Some(false));
        assert!(!stale.folded.contains(&beta));
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn attached_source_search_cancel_preserves_other_window_edits() {
        let source = "fn alpha() {\n    let needle = 1;\n}\nfn beta() {\n    let other = 2;\n}\n";
        let (mut first, path) = open_ready("shared-source-cancel", "rs", source, None);
        first.wait_until("shared symbols", |view| view.outline_ready);
        let alpha = first
            .buffer
            .outline
            .iter()
            .position(|s| s.label.contains("alpha"))
            .unwrap();
        let beta = first
            .buffer
            .outline
            .iter()
            .position(|s| s.label.contains("beta"))
            .unwrap();
        first.set_fold(alpha, Some(true));
        let mut second = first.attached_view(54, 12);
        first.start_search(false);
        first.search_mut().unwrap().query = "needle".to_owned();
        first.refresh_search();
        first.wait_for_search_work();
        assert!(!first.folded.contains(&alpha));
        second.refresh_buffer_state();
        second.set_fold(beta, Some(true));
        first.handle(Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)));
        first.wait_for_search_work();
        assert!(first.folded.contains(&alpha));
        assert!(first.folded.contains(&beta));
        drop(first);
        drop(second);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn one_poll_installs_a_bounded_number_of_results() {
        let path = std::env::temp_dir()
            .join(format!("ov-bounded-poll-{}", std::process::id()))
            .with_extension("py");
        let source: String = (0..40_000).map(|i| format!("x{i} = {i}\n")).collect();
        std::fs::write(&path, &source).unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: None,
            search: None,
            column: None,
        };
        let mut view = SourceView::open(&link, 80, 12).unwrap();
        let (tx, rx) = crate::worker::ui_channel(crate::wake::SOURCE_RESULTS);
        view.result = rx;
        for chunk in 0..MAX_RESULTS_PER_POLL * 2 + 1 {
            tx.send(HighlightResult::Chunk {
                epoch: 0,
                chunk,
                visible: None,
                rows: Ok(Arc::new(vec![String::new()])),
                typed: None,
                syntax: SyntaxColours::default(),
                approximate: false,
            })
            .unwrap();
        }
        view.poll();
        assert!(view.waiting(), "results left over keep the view polling");
        view.poll();
        view.poll();
        assert!(rx_is_empty(&view));
        std::fs::remove_file(path).unwrap();
    }

    fn rx_is_empty(view: &SourceView) -> bool {
        matches!(view.result.try_recv(), Err(mpsc::TryRecvError::Empty))
    }

    #[test]
    fn worker_serves_requests_then_completes_the_full_pass() {
        let source: String = (0..1000).map(|i| format!("fn f{i}() {{}}\n")).collect();
        let (request_tx, request_rx) = mpsc::channel();
        let (result_tx, result_rx) = crate::worker::ui_channel(crate::wake::SOURCE_RESULTS);
        let setup = WorkerSetup {
            #[cfg(test)]
            parsed_lines: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            source: Arc::new(crate::resource::ResourceBytes::new(
                source.clone().into_bytes(),
            )),
            line_starts: None,
            path: PathBuf::from("many.rs"),
            total: 1000,
            delta_rows: None,
            full_eligible: true,
            demand: HighlightDemand::FullCache,
            typed_eligible: true,
            highlight: crate::mode::FUNDAMENTAL_MODE.highlight(),
            syntax: SyntaxColours::default(),
        };
        request_tx
            .send(WorkerInput::Demand(Request {
                epoch: 0,
                chunks: vec![6],
                visible: None,
                full_pass: true,
                syntax: SyntaxColours::default(),
                context: None,
                notification: crate::wake::NotificationContext::capture()
                    .for_worker(crate::wake::SOURCE_RESULTS),
            }))
            .unwrap();
        let worker = thread::spawn(move || highlight_worker(setup, request_rx, result_tx, None));
        let mut rows = IndexMap::default();
        loop {
            match result_rx.recv().unwrap() {
                HighlightResult::Chunk {
                    chunk,
                    rows: got,
                    typed,
                    ..
                } => {
                    assert!(typed.is_some());
                    rows.insert(chunk, got.unwrap());
                }
                HighlightResult::FullComplete(result, _, _) => {
                    result.unwrap();
                    break;
                }
            }
        }
        assert_eq!(rows.len(), 8);
        let expected =
            highlight::highlight_lines(source.as_bytes(), Path::new("many.rs"), 1, 1000, false)
                .unwrap()
                .rows;
        let all: Vec<_> = (0..8)
            .flat_map(|chunk| rows[&chunk].iter().cloned())
            .collect();
        assert_eq!(all, expected);
        drop(request_tx);
        worker.join().unwrap();
    }

    /// A theme file whose `nord` names bat's Nord, whose `plain` sets a
    /// face only, and whose `storage` sets the storage keywords' face.
    fn syntax_themes() -> faces::FacesFile {
        let (file, problems) = faces::parse_faces_file(
            "[themes.nord]\nsyntax-theme = \"Nord\"\n\
             [themes.plain]\norg-tag = { fg = \"#123456\" }\n\
             [themes.storage]\nsyntax-keyword-storage = { fg = \"#ff0000\" }\n",
        );
        assert!(problems.is_empty(), "{problems:?}");
        file
    }

    fn wait_until_styled(view: &mut SourceView) {
        if !buffer::StyledRows::visible_rows_styled(view) {
            view.wait_until("the rows on screen", SourceView::first_viewport_ready);
        }
    }

    #[test]
    fn a_change_of_syntax_theme_highlights_the_source_again() {
        let path = std::env::temp_dir()
            .join(format!("ov-source-syntax-theme-{}", std::process::id()))
            .with_extension("rs");
        std::fs::write(&path, "fn main() { let answer = \"forty-two\"; }\n").unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: None,
            search: None,
            column: None,
        };
        let themes = syntax_themes();
        faces::activate(&[]);
        let mut view = SourceView::open(&link, 80, 12).unwrap();
        wait_until_styled(&mut view);
        let default_row = view.cache[&0][0].clone();
        assert!(!view.restyle(), "nothing changed");

        // Faces alone: the highlighted rows stand.
        faces::activate(&[&themes.themes["plain"]]);
        assert!(!view.restyle());
        assert_eq!(view.cache[&0][0], default_row);

        // Another syntax theme: the rows go at once, so the window holds its
        // frame until they come back in the new colours.
        faces::activate(&[&themes.themes["nord"]]);
        assert!(view.restyle());
        assert!(!view.first_viewport_ready());
        wait_until_styled(&mut view);
        let nord_row = view.cache[&0][0].clone();
        assert_eq!(
            ov_text::strip_ansi(&nord_row),
            ov_text::strip_ansi(&default_row)
        );
        assert_ne!(nord_row, default_row);
        let nord = themes.themes["nord"].settings.syntax_theme;
        let assets = highlight::Assets::load();
        let source = b"fn main() { let answer = \"forty-two\"; }\n";
        let mut expected = highlight::TreeHighlighter::new(
            source,
            None,
            &crate::mode::RUST_COLOUR,
            assets.theme(nord),
            faces::SyntaxFaces::default(),
            false,
        );
        assert_eq!(expected.rows(0, false).unwrap().rows[0], nord_row);

        // A syntax face over the syntax theme: the rows go again, and only
        // the storage keywords change colour.
        faces::activate(&[&themes.themes["nord"], &themes.themes["storage"]]);
        assert!(view.restyle());
        wait_until_styled(&mut view);
        let storage_row = view.cache[&0][0].clone();
        assert!(
            storage_row.starts_with("\x1b[38;2;255;0;0mfn"),
            "{storage_row:?}"
        );
        assert!(storage_row.contains("\x1b[38;2;255;0;0mlet"));
        assert_eq!(
            storage_row.replace("38;2;255;0;0m", "38;2;129;161;193m"),
            nord_row
        );

        // Back to bat's default.
        faces::activate(&[]);
        assert!(view.restyle());
        wait_until_styled(&mut view);
        assert_eq!(view.cache[&0][0], default_row);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn syntax_faces_leave_syntect_sources_alone() {
        let path = std::env::temp_dir()
            .join(format!("ov-source-syntax-faces-{}", std::process::id()))
            .with_extension("py");
        std::fs::write(&path, "def main():\n    return 'forty-two'\n").unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: None,
            search: None,
            column: None,
        };
        faces::activate(&[]);
        let mut view = SourceView::open(&link, 80, 12).unwrap();
        wait_until_styled(&mut view);
        let row = view.cache[&0][0].clone();
        faces::activate(&[&syntax_themes().themes["storage"]]);
        assert!(!view.restyle(), "a syntax face restyled a syntect source");
        assert_eq!(view.cache[&0][0], row);
        faces::activate(&[]);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn results_in_colours_the_view_has_left_are_dropped() {
        let path = std::env::temp_dir()
            .join(format!("ov-source-stale-theme-{}", std::process::id()))
            .with_extension("rs");
        let source: String = (0..1000).map(|i| format!("fn f{i}() {{}}\n")).collect();
        std::fs::write(&path, &source).unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: None,
            search: None,
            column: None,
        };
        let themes = syntax_themes();
        faces::activate(&[]);
        let mut view = SourceView::open(&link, 80, 12).unwrap();
        let (tx, rx) = crate::worker::ui_channel(crate::wake::SOURCE_RESULTS);
        view.result = rx;
        faces::activate(&[&themes.themes["nord"]]);
        assert!(view.restyle());
        assert!(view.full_pending);
        let nord = themes.themes["nord"].settings.syntax_theme;
        for (rows, syntax) in [("old colours", None), ("new colours", nord)] {
            tx.send(HighlightResult::Chunk {
                epoch: 0,
                chunk: 0,
                visible: None,
                rows: Ok(Arc::new(vec![rows.to_owned()])),
                typed: None,
                syntax: SyntaxColours {
                    theme: syntax,
                    ..SyntaxColours::default()
                },
                approximate: false,
            })
            .unwrap();
        }
        tx.send(HighlightResult::FullComplete(
            Ok(()),
            SyntaxColours::default(),
            0,
        ))
        .unwrap();
        view.poll();
        assert_eq!(&**view.cache.get(&0).unwrap(), &["new colours"]);
        assert!(view.full_pending, "the old pass's end is not this one's");
        assert!(view.error.is_none(), "{:?}", view.error);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn chunk_results_from_superseded_requests_are_kept() {
        let path = std::env::temp_dir()
            .join(format!("ov-source-stale-chunk-{}", std::process::id()))
            .with_extension("py");
        let source: String = (0..1000).map(|i| format!("x{i} = {i}\n")).collect();
        std::fs::write(&path, &source).unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: None,
            search: None,
            column: None,
        };
        let mut view = SourceView::open(&link, 80, 12).unwrap();
        let (tx, rx) = crate::worker::ui_channel(crate::wake::SOURCE_RESULTS);
        view.result = rx;
        view.pending.clear();
        tx.send(HighlightResult::Chunk {
            epoch: 0,
            chunk: 5,
            visible: None,
            rows: Ok(Arc::new(vec![
                "\x1b[38;2;1;2;3mx640 = 640\x1b[0m".to_owned()
            ])),
            typed: None,
            syntax: SyntaxColours::default(),
            approximate: false,
        })
        .unwrap();
        view.poll();
        assert!(view.cache.contains_key(&5));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn highlighting_failure_keeps_plain_source_visible() {
        let path = std::env::temp_dir()
            .join(format!("ov-source-fallback-{}", std::process::id()))
            .with_extension("mjs");
        std::fs::write(&path, "export const answer = 42;\n").unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: None,
            search: None,
            column: None,
        };
        let mut view = SourceView::open(&link, 80, 12).unwrap();
        let (tx, rx) = crate::worker::ui_channel(crate::wake::SOURCE_RESULTS);
        view.result = rx;
        view.pending.insert(0);
        tx.send(HighlightResult::Chunk {
            epoch: 0,
            chunk: 0,
            visible: None,
            rows: Err("Syntax highlighting failed".to_owned()),
            typed: None,
            syntax: SyntaxColours::default(),
            approximate: false,
        })
        .unwrap();
        assert!(view.poll());
        assert_eq!(view.cache[&0][0], "export const answer = 42;");
        assert_eq!(view.echo_message(), Some("Syntax highlighting failed"));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn source_current_line_highlight_waits_for_navigation() {
        let path = std::env::temp_dir()
            .join(format!("ov-source-line-highlight-{}", std::process::id()))
            .with_extension("rs");
        std::fs::write(&path, "fn first() {}\nfn second() {}\n").unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: None,
            search: None,
            column: None,
        };
        let mut view = SourceView::open(&link, 80, 12).unwrap();
        let mut frame = Canvas::new(200, 60);
        view.draw(&mut frame).unwrap();
        assert!(!frame
            .ansi()
            .contains(super::super::faces::SELECTED_LINE.ansi));

        view.go_to(2);
        let mut frame = Canvas::new(200, 60);
        view.draw(&mut frame).unwrap();
        assert!(frame
            .ansi()
            .contains(super::super::faces::SELECTED_LINE.ansi));

        view.external_picker_rows = Some(5);
        let mut frame = Canvas::new(200, 60);
        view.draw(&mut frame).unwrap();
        assert!(!frame
            .ansi()
            .contains(super::super::faces::SELECTED_LINE.ansi));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn visible_pending_source_row_uses_cells_then_cached_syntax_stays_colored() {
        let path = std::env::temp_dir()
            .join(format!("ov-source-cell-row-{}", std::process::id()))
            .with_extension("rs");
        std::fs::write(&path, "let sample = 42;\n").unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: None,
            search: None,
            column: None,
        };
        let mut view = SourceView::open(&link, 40, 12).unwrap();
        view.cache.clear();
        let mut frame = Canvas::new(200, 60);
        view.draw(&mut frame).unwrap();
        let pending = frame.ansi();
        assert!(pending.contains("let sample = 42;"));
        assert!(!pending.contains(super::super::faces::SELECTED_LINE.ansi));

        view.cache.insert(
            0,
            Arc::new(vec![
                "\x1b[38;2;125;200;125mlet sample = 42;\x1b[0m".to_owned()
            ]),
        );
        let mut frame = Canvas::new(200, 60);
        view.draw(&mut frame).unwrap();
        let cached = frame.ansi();
        assert!(cached.contains("\x1b[38;2;125;200;125mlet sample = 42;"));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn ready_typed_syntax_never_reconstructs_literal_geometry() {
        let source: String = (0..80)
            .map(|i| format!("fn item_{i}() {{ let text = \"source text with several tokens and wrapping\"; }}\n"))
            .collect();
        let (mut view, path) = open_ready("typed-reuse-geometry", "rs", &source, None);
        view.wait_until("complete typed rows", |view| {
            view.typed_cache
                .get(&0)
                .is_some_and(|chunk| (0..80).all(|i| chunk.row(i).is_some()))
        });
        for width in [100, 54] {
            view.resize(width, 30);
            view.wait_for_first_viewport(&WorkerPermit::for_test())
                .unwrap();
            view.literal_styled.fill(false);
            let backing = view.literal_lines[0].rows.as_ptr();
            let proof = view.literal_lines[0].rows[0].positions.clone();
            for lines in [32, 64] {
                let (_, count) = crate::alloc_count::count_allocations(|| {
                    for line in 1..=lines {
                        view.prepare_literal_line(line);
                    }
                });
                assert_eq!(count, 0, "first typed styling: {lines} lines at {width}");
            }
            assert_eq!(view.literal_lines[0].rows.as_ptr(), backing);
            assert_eq!(view.literal_lines[0].rows[0].positions, proof);
            assert!(
                !view.literal_styled[0],
                "typed coverage is not retained ANSI styling"
            );
            let typed = std::mem::take(&mut view.typed_cache);
            view.prepare_literal_line(1);
            assert!(
                view.literal_styled[0],
                "retired typed rows must allow ANSI fallback"
            );
            view.typed_cache = typed;
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn typed_geometry_reuse_matches_ansi_fallback_cells_and_link_faces() {
        let source = "fn first() { let text = \"several words with spaces and punctuation\"; } // [[file:other.org][the label]] end\nfn second() {}\n";
        for width in [100, 54] {
            for wrapped in [true, false] {
                let (mut view, path) = open_ready(
                    &format!("typed-geometry-parity-{width}-{wrapped}"),
                    "rs",
                    source,
                    None,
                );
                view.wait_until("typed and ANSI rows", |view| {
                    view.typed_cache
                        .get(&0)
                        .is_some_and(|rows| rows.row(0).is_some())
                        && view.row_styled(1)
                });
                if !wrapped {
                    view.buffer.line_wrap.toggle();
                }
                view.resize(width, 24);
                view.wait_for_first_viewport(&WorkerPermit::for_test())
                    .unwrap();
                let now = Instant::now();
                let mut typed = Canvas::new(width, 24);
                view.draw_at(&mut typed, now).unwrap();
                let typed_rows = std::mem::take(&mut view.typed_cache);
                view.literal_styled.fill(false);
                // Force the existing ANSI-only fallback. Neither its glyphs
                // nor its colors may differ from the typed path.
                for line in 1..=view.total {
                    view.prepare_literal_line(line);
                }
                let mut fallback = Canvas::new(width, 24);
                view.draw_at(&mut fallback, now).unwrap();
                view.typed_cache = typed_rows;
                assert_eq!(typed.text_rows(), fallback.text_rows());
                for row in 0..24 {
                    for column in 0..width {
                        let left = typed.row(row)[column];
                        let right = fallback.row(row)[column];
                        assert_eq!(
                            typed.palette.rgb_of(left.fg),
                            fallback.palette.rgb_of(right.fg),
                            "foreground at {row},{column}, {width}, {wrapped}"
                        );
                        assert_eq!(
                            typed.palette.rgb_of(left.bg),
                            fallback.palette.rgb_of(right.bg),
                            "background at {row},{column}, {width}, {wrapped}"
                        );
                        assert_eq!(
                            left.attrs, right.attrs,
                            "attributes at {row},{column}, {width}, {wrapped}"
                        );
                    }
                }
                std::fs::remove_file(path).unwrap();
            }
        }
    }

    #[test]
    fn typed_style_replacement_overrides_retained_ansi_without_reflow() {
        let source = "let answer = 42;\n";
        let (mut view, path) = open_ready("typed-replacement-geometry", "rs", source, None);
        view.wait_until("typed and ANSI rows", |view| {
            view.typed_cache
                .get(&0)
                .is_some_and(|rows| rows.row(0).is_some())
                && view.row_styled(1)
        });
        view.typed_cache.clear();
        view.prepare_literal_line(1);
        assert!(view.literal_styled[0]);
        let backing = view.literal_lines[0].rows.as_ptr();
        let now = Instant::now();
        let mut original = Canvas::new(80, 24);
        view.draw_at(&mut original, now).unwrap();

        let color = [12, 200, 111];
        let style = syntect::highlighting::Style {
            foreground: syntect::highlighting::Color {
                r: color[0],
                g: color[1],
                b: color[2],
                a: 255,
            },
            background: syntect::highlighting::Color {
                r: 1,
                g: 2,
                b: 3,
                a: 0,
            },
            font_style: syntect::highlighting::FontStyle::BOLD
                | syntect::highlighting::FontStyle::UNDERLINE,
        };
        let mut builder = typed_syntax::TypedChunkBuilder::new(1);
        builder.push_line(source, &[(style, source)], false);
        view.typed_cache.insert(0, Arc::new(builder.finish()));
        // Syntax publication invalidates ANSI readiness but not source geometry.
        view.literal_styled[0] = false;
        view.prepare_literal_line(1);
        assert_eq!(view.literal_lines[0].rows.as_ptr(), backing);
        let mut replacement = Canvas::new(80, 24);
        view.draw_at(&mut replacement, now).unwrap();
        assert_eq!(original.text_rows(), replacement.text_rows());
        let row = replacement
            .text_rows()
            .iter()
            .position(|row| row.starts_with("let answer"))
            .unwrap();
        for column in 0..source.trim_end().len() {
            let cell = replacement.row(row)[column];
            assert_eq!(replacement.palette.rgb_of(cell.fg), Some(color));
            assert_eq!(
                cell.attrs & (ov_render::Face::BOLD | ov_render::Face::UNDERLINE),
                ov_render::Face::BOLD | ov_render::Face::UNDERLINE
            );
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn typed_syntax_chunk_reaches_visible_cell_row() {
        let path = std::env::temp_dir()
            .join(format!("ov-source-typed-row-{}", std::process::id()))
            .with_extension("rs");
        std::fs::write(&path, "let answer = 42;\n").unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: None,
            search: None,
            column: None,
        };
        let mut view = SourceView::open(&link, 40, 12).unwrap();
        view.wait_until("typed syntax chunk", |view| {
            view.typed_cache.contains_key(&0)
        });
        let row = view
            .typed_cache
            .get(&0)
            .and_then(|chunk| chunk.row(0))
            .unwrap();
        let mut expected = Canvas::new(40, 1);
        let end = expected.text(0, 0, "let answer = 42;", 39);
        paint_syntax(&mut expected, 0, end, row, None);
        let mut frame = Canvas::new(40, 12);
        view.draw(&mut frame).unwrap();
        // At the top of the file the first row draws line 1, with no header.
        assert_eq!(frame.row_ansi(0), expected.row_ansi(0));
        assert!(frame.row(0)[0].fg != canvas::DEFAULT_COLOR);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn landing_pulse_composes_in_visible_source_row() {
        let path = std::env::temp_dir()
            .join(format!("ov-source-pulse-row-{}", std::process::id()))
            .with_extension("rs");
        std::fs::write(&path, "let answer = 42;\n").unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: None,
            search: None,
            column: None,
        };
        let mut view = SourceView::open(&link, 40, 12).unwrap();
        view.cache.clear();
        let pulse = super::super::LinkPulse::new(1, "answer".to_owned());
        // Compose at the pulse's peak (300 ms in) by passing the time, so a
        // stalled machine cannot move the test past the pulse window.
        let now = pulse.started + Duration::from_millis(300);
        view.link_flash = Some(pulse);
        let mut frame = Canvas::new(200, 60);
        view.draw_at(&mut frame, now).unwrap();
        assert!(frame.ansi().contains("\x1b[48;2;44;93;164manswer"));
        // The time decides the pulse, not the wall clock: a second later it
        // has ended.
        let mut stalled = Canvas::new(200, 60);
        view.draw_at(&mut stalled, now + Duration::from_secs(1))
            .unwrap();
        assert!(!stalled.ansi().contains("\x1b[48;2;44;93;164manswer"));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn elisp_shows_plain_rows_then_installs_one_background_full_cache() {
        let path = std::env::temp_dir()
            .join(format!("ov-elisp-full-cache-{}", std::process::id()))
            .with_extension("el");
        let source = (0..300)
            .map(|index| format!("(defun sample-{index} () {index})\n"))
            .collect::<String>();
        std::fs::write(&path, source).unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: None,
            search: None,
            column: None,
        };
        let mut view = SourceView::open(&link, 80, 20).unwrap();
        view.cache.clear();
        let mut frame = Canvas::new(200, 60);
        view.draw(&mut frame).unwrap();
        assert!(frame.ansi().contains("sample-0"));
        view.wait_until("full Elisp syntax cache", |view| view.fully_cached);
        assert_eq!(view.cache.len(), 300usize.div_ceil(CHUNK));
        view.resize(60, 20);
        assert!(view.fully_cached, "a resize keeps the full cache");
        assert!(!view.full_pending);
        assert_eq!(view.cache.len(), 300usize.div_ceil(CHUNK));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_deep_open_requests_syntax_only_for_its_target() {
        // Over 64 KiB, so the first layout is a partial window laid out
        // before the jump is placed.
        let path = std::env::temp_dir()
            .join(format!("ov-deep-open-demand-{}", std::process::id()))
            .with_extension("rs");
        let source = (0..4000)
            .map(|index| format!("fn sample_{index}() -> usize {{ {index} }}\n"))
            .collect::<String>();
        assert!(source.len() > 64 * 1024);
        std::fs::write(&path, source).unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: Some(3900),
            search: None,
            column: None,
        };
        let mut view = SourceView::open(&link, 80, 20).unwrap();
        assert_ne!(view.optional_work() & SOURCE_DEMAND_DIRTY, 0);
        view.submit_visible_demand();
        assert!(!view.requested.is_empty());
        assert!(
            view.requested.iter().all(|chunk| *chunk >= 3800 / CHUNK),
            "requested {:?}",
            view.requested
        );
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn fulfilled_whole_file_demand_survives_geometry_folds_and_marks_without_scanning() {
        use super::super::buffer::StyledRows;
        let source = (0..300)
            .map(|i| format!("fn sample_{i}() {{\n    let value = {i};\n}}\n"))
            .collect::<String>();
        let (mut view, path) = open_ready("fulfilled-demand", "rs", &source, None);
        view.wait_until("complete exact syntax cache", |view| view.fully_cached);
        assert!(view.partial.is_empty() && view.approximate.is_empty());
        let scans = view.request_scans;
        view.go_to(400);
        view.push_mark(view.current_mark());
        view.set_fold(0, Some(true));
        view.zoom_to(150);
        view.resize(54, 30);
        view.wait_until("changed geometry", |view| !view.geometry_pending());
        assert_eq!(view.request_scans, scans, "all source rows remain exact");
        assert!(view.visible_rows_styled());
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                view.request_visible();
                assert!(view.visible_rows_styled());
            }
        });
        assert_eq!(allocations, 0);
        assert_eq!(view.request_scans, scans);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn whole_file_demand_proof_rejects_changed_demand_and_incomplete_or_retired_rows() {
        let source = (0..300)
            .map(|i| format!("fn sample_{i}() {{}}\n"))
            .collect::<String>();
        let (mut view, path) = open_ready("fulfilled-demand-invalidation", "rs", &source, None);
        view.wait_until("complete exact syntax cache", |view| view.fully_cached);
        view.go_to(1);
        let mut scans = view.request_scans;
        // A demand change must reach the source service even with no missing rows.
        view.request_visible_with_demand(HighlightDemand::Nearby);
        view.submit_visible_demand();
        assert_eq!(view.request_scans, scans + 1);
        scans = view.request_scans;
        view.request_visible();
        view.submit_visible_demand();
        assert_eq!(view.request_scans, scans);

        view.cache.remove(&0);
        view.request_visible();
        view.submit_visible_demand();
        assert_eq!(view.request_scans, scans + 1);
        assert!(view.requested.contains(&0));
        assert!(
            view.pending.contains(&0),
            "missing exact rows are requested again"
        );
        view.wait_until("restored exact chunk", |view| view.cache.contains_key(&0));

        view.partial.insert(0, [false; CHUNK]);
        scans = view.request_scans;
        view.request_visible();
        view.submit_visible_demand();
        assert_eq!(view.request_scans, scans + 1);
        view.partial.clear();
        view.approximate.insert(0);
        scans = view.request_scans;
        view.request_visible();
        view.submit_visible_demand();
        assert_eq!(view.request_scans, scans + 1);
        view.approximate.clear();

        view.suspend_highlighting();
        assert!(!view.fully_cached);
        scans = view.request_scans;
        view.resume_highlighting();
        view.submit_visible_demand();
        assert!(
            view.request_scans > scans,
            "cancellation retires the complete-cache proof"
        );
        assert!(!view.pending.is_empty());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn rust_installs_full_syntax_cache_after_cold_jump() {
        let path = std::env::temp_dir()
            .join(format!("ov-rust-full-cache-{}", std::process::id()))
            .with_extension("rs");
        let source = (0..300)
            .map(|index| format!("fn sample_{index}() -> usize {{ {index} }}\n"))
            .collect::<String>();
        std::fs::write(&path, source).unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: Some(290),
            search: None,
            column: None,
        };
        let mut view = SourceView::open(&link, 80, 20).unwrap();
        let mut frame = Canvas::new(200, 60);
        view.draw(&mut frame).unwrap();
        assert!(frame.ansi().contains("sample_"));
        view.wait_until("full Rust syntax cache", |view| view.fully_cached);
        assert_eq!(view.cache.len(), 300usize.div_ceil(CHUNK));
        assert!(view.colored_source_line(290).contains("\x1b["));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_height_only_shrink_scrolls_just_enough_to_show_point() {
        let source = (1..=40)
            .map(|n| format!("// needle{n}\nfn function_number_{n}() -> u32 {{\n    {n}\n}}\n\n"))
            .collect::<String>();
        for width in [100, 54] {
            let (mut view, path) = open_ready("height-shrink", "rs", &source, None);
            view.resize(width, 30);
            view.move_point(20);
            let before = view.window_rows();
            assert_eq!(before.top, 0, "point moved without scrolling");
            let point = before.point;
            // Still visible after a shrink: neither point nor the top moves.
            view.resize(width, 24);
            assert_eq!(view.window_rows().top, 0);
            // Point falls below the shorter body: scroll until it is the
            // last row shown, as Emacs does, without moving point.
            view.resize(width, 10);
            let rows = view.window_rows();
            assert_eq!(rows.point, point);
            assert!(rows.top > 0);
            assert_eq!(rows.top as usize + rows.height - 1, point, "{width}");
            let shown = (rows.top as usize..rows.top as usize + rows.height)
                .filter_map(|row| view.visible.line_at(row))
                .collect::<Vec<_>>();
            assert!(shown.contains(&view.point), "{width}: {shown:?}");
            std::fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn resize_keeps_the_syntax_cache_and_leaving_the_tree_requests_syntax() {
        let path = std::env::temp_dir()
            .join(format!("ov-resize-cache-{}", std::process::id()))
            .with_extension("rs");
        let source = (0..300)
            .map(|index| format!("fn sample_{index}() -> usize {{ {index} }}\n"))
            .collect::<String>();
        std::fs::write(&path, source).unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: Some(150),
            search: None,
            column: None,
        };
        let mut view = SourceView::open(&link, 80, 20).unwrap();
        view.wait_until("full syntax cache and outline", |view| {
            view.fully_cached && view.outline_ready
        });
        assert!(view.fully_cached);
        view.handle(Event::Resize(54, 20));
        view.wait_for_search_work();
        view.handle(Event::Resize(120, 30));
        view.wait_for_search_work();
        assert!(view.fully_cached);
        assert_eq!(view.cache.len(), 300usize.div_ceil(CHUNK));
        assert!(!view.waiting());
        assert!(view.first_viewport_has_syntax_color());

        view.handle(Event::Key(KeyEvent::new(
            KeyCode::Char('t'),
            KeyModifiers::NONE,
        )));

        view.wait_for_search_work();

        view.handle(Event::Key(KeyEvent::new(
            KeyCode::Char('t'),
            KeyModifiers::NONE,
        )));

        view.wait_for_search_work();
        assert!(view.tree_only());
        // Rows the contents need went missing while the tree was open.
        view.cache.clear();
        view.fully_cached = false;
        view.handle(Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)));
        view.wait_for_search_work();
        assert!(!view.tree_only());
        view.submit_visible_demand();
        assert!(
            !view.pending.is_empty(),
            "leaving the tree must request syntax"
        );
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn source_header_holds_a_shrinking_breadcrumb_only_while_scrolling_fast() {
        use super::super::header_line::HEADER_HOLD;
        let path = std::env::temp_dir()
            .join(format!("ov-header-hold-{}", std::process::id()))
            .with_extension("rs");
        let mut source = String::from("fn alpha() {\n");
        for index in 0..80 {
            source.push_str(&format!("    let _alpha_{index} = {index};\n"));
        }
        source.push_str("}\n\nfn beta() {\n");
        for index in 0..80 {
            source.push_str(&format!("    let _beta_{index} = {index};\n"));
        }
        source.push_str("}\n");
        std::fs::write(&path, source).unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: Some(50),
            search: None,
            column: None,
        };
        let mut view = SourceView::open(&link, 80, 12).unwrap();
        view.wait_for_outline();
        assert!(view.outline_ready);
        let now = Instant::now();
        let at = |millis| now + Duration::from_millis(millis);
        let header = |view: &mut SourceView, at: Instant| {
            view.with_header(|header, view| header.refresh(view, at))
        };
        assert!(header(&mut view, now));
        assert!(view.header.segments()[0].2.contains("alpha"));

        // Visible declarations retain the breadcrumb at every scroll pace.
        view.go_to(84);
        assert!(header(&mut view, at(10)));
        assert!(view.header.segments()[0].2.contains("beta"));
        view.go_to(120);
        assert!(!header(&mut view, at(20)));
        view.go_to(86);
        assert!(!header(&mut view, at(30)));

        // Leaving the symbol for the gap still shrinks immediately when slow.
        view.go_to(83);
        assert!(header(&mut view, at(40)));
        assert!(view.header.segments().is_empty());
        view.go_to(120);
        assert!(header(&mut view, at(50)));
        view.header.note_pace(Some(at(10_000)));
        view.go_to(83);
        // The window start and point agree here.
        view.top = view.visible.row_of(83).unwrap();
        assert!(!header(&mut view, at(60)));
        assert!(view.header.segments()[0].2.contains("beta"));
        assert_eq!(view.header.due(), Some(at(60) + HEADER_HOLD));
        assert!(!header(&mut view, at(59) + HEADER_HOLD));
        assert!(header(&mut view, at(60) + HEADER_HOLD));
        assert!(view.header.segments().is_empty());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn source_header_follows_the_top_row_only_while_scrolling_fast() {
        let path = std::env::temp_dir()
            .join(format!("ov-header-anchor-{}", std::process::id()))
            .with_extension("rs");
        let mut source = String::from("fn alpha() {\n");
        for index in 0..80 {
            source.push_str(&format!("    let _alpha_{index} = {index};\n"));
        }
        source.push_str("}\n\nfn beta() {\n");
        for index in 0..80 {
            source.push_str(&format!("    let _beta_{index} = {index};\n"));
        }
        source.push_str("}\n");
        std::fs::write(&path, source).unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: Some(120),
            search: None,
            column: None,
        };
        let mut view = SourceView::open(&link, 80, 12).unwrap();
        view.wait_for_outline();
        assert!(view.outline_ready);
        let now = Instant::now();
        let at = |millis| now + Duration::from_millis(millis);
        // Point in beta, the top row in alpha.
        view.go_to(120);
        view.top = view.visible.row_of(40).unwrap();
        view.header.note_pace(None);
        assert!(view.header_segments(now)[0].2.contains("beta"));
        view.header.note_pace(Some(at(100)));
        assert!(view.header_segments(at(10))[0].2.contains("alpha"));
        assert_eq!(view.header.due(), Some(at(100)));
        assert!(view.header.expire(at(100)));
        assert!(view.header_segments(at(100))[0].2.contains("beta"));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn wide_tsv_rows_never_emit_terminal_tabs_or_carriage_returns() {
        let path = std::env::temp_dir()
            .join(format!("ov-wide-tsv-{}", std::process::id()))
            .with_extension("tsv");
        let source = format!(
            "first\tsecond\tthird\r\n1\t{}\t3\r\n4\t5\t6\r\n",
            "long".repeat(60)
        );
        std::fs::write(&path, source).unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: None,
            search: None,
            column: None,
        };
        let mut view = SourceView::open(&link, 80, 12).unwrap();
        view.wait_until("first chunk", |view| view.cache.contains_key(&0));
        assert_eq!(view.cache.get(&0).map(|rows| rows.len()), Some(3));
        let mut frame = Canvas::new(200, 60);
        view.draw(&mut frame).unwrap();
        let frame = frame.ansi();
        assert!(!frame.contains('\t'));
        assert!(!frame.contains('\r'));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn source_header_keeps_visible_impl_and_method_without_warm_allocations() {
        use super::super::window::CompanionView;
        use crate::alloc_count::count_allocations;
        let text = "struct Widget;\nimpl Widget {\n    fn run(&self) {\n        let value = 1;\n    }\n}\n";
        for width in [100, 54] {
            let (mut view, path) = open_ready("source-visible-parents", "rs", text, None);
            view.wait_for_outline();
            view.resize(width, 30);
            view.go_to(4);
            view.top = 0;
            let now = Instant::now();
            let chain = view.header_segments(now);
            assert_eq!(chain.len(), 2);
            assert!(chain[0].2.contains("impl Widget"), "{chain:?}");
            assert!(chain[1].2.contains("fn run"), "{chain:?}");
            let entry = view.current_symbol_index().unwrap();
            assert!(view.entry_on_screen(entry));
            assert!(view.entry_on_screen(view.outline_parent(entry).unwrap()));
            let mut canvas = Canvas::new(width, 30);
            let rect = super::super::canvas::Rect {
                x: 0,
                y: 0,
                width,
                height: 1,
            };
            let mut sweep = |view: &mut SourceView| {
                for point in [0, 1, 2, 3, 4, 5, 3] {
                    view.point = point;
                    view.with_header(|header, view| header.draw(view, &mut canvas, rect, now));
                }
            };
            sweep(&mut view);
            let (_, allocations) = count_allocations(|| {
                for _ in 0..32 {
                    sweep(&mut view);
                }
            });
            assert_eq!(allocations, 0);
            key(&mut view, KeyCode::Char('t'), KeyModifiers::NONE);
            if !view.tree_focused() {
                key(&mut view, KeyCode::Char('t'), KeyModifiers::NONE);
            }
            assert!(view.tree_focused());
            assert_eq!(view.header_segments(now), chain);
            std::fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn imenu_header_keeps_visible_symbols() {
        let path = std::env::temp_dir()
            .join(format!("ov-source-header-{}", std::process::id()))
            .with_extension("rs");
        let mut contents = String::from("fn long_function() {\n");
        for index in 0..40 {
            contents.push_str(&format!("    let value_{index} = {index};\n"));
        }
        contents.push_str("}\n");
        std::fs::write(&path, contents).unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: Some(1),
            search: None,
            column: None,
        };
        let mut view = SourceView::open(&link, 80, 12).unwrap();
        view.wait_for_outline();
        assert!(view.outline_ready);
        assert_eq!(
            view.header_segments(Instant::now())[0].2,
            "fn long_function"
        );
        view.go_to(30);
        assert_eq!(
            view.header_segments(Instant::now())[0].2,
            "fn long_function"
        );
        view.go_to(1);
        assert_eq!(
            view.header_segments(Instant::now())[0].2,
            "fn long_function"
        );
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn cancelled_search_returns_the_header_to_the_start_line() {
        let path = std::env::temp_dir()
            .join(format!("ov-header-cancel-{}", std::process::id()))
            .with_extension("rs");
        let mut contents = String::from("fn long_function() {\n");
        for index in 0..40 {
            contents.push_str(&format!("    let value_{index} = {index};\n"));
        }
        contents.push_str("}\n");
        std::fs::write(&path, contents).unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: Some(1),
            search: None,
            column: None,
        };
        let mut view = SourceView::open(&link, 80, 12).unwrap();
        view.wait_for_outline();
        assert!(view.outline_ready);
        let origin = view.header_segments(Instant::now());
        assert_eq!(origin[0].2, "fn long_function");
        key(&mut view, KeyCode::Char('s'), KeyModifiers::CONTROL);
        for ch in "value_35".chars() {
            key(&mut view, KeyCode::Char(ch), KeyModifiers::NONE);
        }
        assert_eq!(view.point, 37);
        assert_eq!(
            view.header_segments(Instant::now())[0].2,
            "fn long_function",
            "the search moved into the function"
        );
        key(&mut view, KeyCode::Char('g'), KeyModifiers::CONTROL);
        assert_eq!(view.point, 1);
        assert_eq!(view.header_segments(Instant::now()), origin);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn imenu_on_a_file_without_an_outline_echoes_instead_of_opening() {
        let path = std::env::temp_dir()
            .join(format!("ov-no-outline-imenu-{}", std::process::id()))
            .with_extension("txt");
        std::fs::write(&path, "a: 1\nb: 2\n").unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: Some(1),
            search: None,
            column: None,
        };
        let mut view = SourceView::open(&link, 80, 24).unwrap();
        view.wait_for_outline();
        assert!(view.outline_ready);
        key(&mut view, KeyCode::Char('t'), KeyModifiers::ALT);
        assert!(view.picker.is_none());
        assert_eq!(view.echo_message(), Some("No outline for this file"));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn r_is_left_to_the_loop_and_the_view_lists_its_own_marks() {
        use super::buffer::BufferMarks;
        let path = std::env::temp_dir().join(format!("ov-file-marks-{}.rs", std::process::id()));
        let contents = (1..=60)
            .map(|line| format!("// line {line}\n"))
            .collect::<String>();
        std::fs::write(&path, contents).unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: Some(5),
            search: None,
            column: None,
        };
        let mut view = SourceView::open(&link, 80, 16).unwrap();
        assert!(view.own_marks().is_empty());
        assert_eq!(view.input_mode(), None);
        view.go_to(40);
        view.push_mark(SourceMark {
            exact: None,
            line: 5,
            column: 1,
            screen_offset: 0,
        });
        // A plain `r` reaching the view opens nothing in it; the loop opens
        // the one mark picker for `r` and `g m`.
        view.handle(Event::Key(KeyEvent::new(
            KeyCode::Char('r'),
            KeyModifiers::NONE,
        )));
        view.wait_for_search_work();
        assert_eq!(view.input_mode(), None);
        assert!(view.accepts_global_mark_keys());
        // The view answers the picker with its own marks.
        let lines: Vec<_> = view
            .own_marks()
            .iter()
            .map(|mark| mark.source_line)
            .collect();
        assert_eq!(lines, vec![5]);
        view.clear_marks();
        assert!(view.own_marks().is_empty());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn g_m_previews_a_far_mark_with_the_current_line_once_it_is_coloured() {
        use super::buffer::{hold_for_styling, StyledRows};
        // Past the whole-file pass, so rows far down are highlighted only
        // when asked for. Emacs Lisp has no tree-sitter colouring, so the far
        // rows wait for syntect long enough to observe the hold.
        let contents = (1..=40_000)
            .map(|line| format!("fn item_{line}() -> usize {{ {line} }}\n"))
            .collect::<String>();
        let (mut view, path) = open_ready("file-marks-far", "el", &contents, Some(1));
        view.wait_until(
            "the first rows highlighted",
            SourceView::first_viewport_ready,
        );
        view.push_mark(SourceMark {
            exact: None,
            line: 1,
            column: 1,
            screen_offset: 0,
        });
        view.push_mark(SourceMark {
            exact: None,
            line: 39_000,
            column: 1,
            screen_offset: 3,
        });
        // `g m` previews the file on screen through the one preview
        // pipeline, which moves point in place in a view it loaded.
        buffer::PickerPanel::set_picker(
            &mut view,
            Some(buffer::PickerRows {
                contents_only: true,
                rows: 6,
                current_line: PreviewOptions::FILE_MARKS.current_line,
            }),
        );
        assert!(view.previewing());
        assert_eq!(
            view.current_line_highlight.in_picker(),
            PreviewOptions::FILE_MARKS.current_line
        );
        // The picker moved to the far mark in place; the frame is held until
        // its rows are coloured, never drawn plain.
        view.restore_external_mark(SourceMark {
            exact: None,
            line: 39_000,
            column: 1,
            screen_offset: 3,
        });
        let mut since = None;
        let now = Instant::now();
        assert!(hold_for_styling(&mut view, &mut since, now));
        if !view.visible_rows_styled() {
            view.wait_until("the rows on screen", SourceView::first_viewport_ready);
        }
        assert!(!hold_for_styling(&mut view, &mut since, Instant::now()));
        assert!(view.first_viewport_has_syntax_color());
        // `g m` previews a location: its line is highlighted.
        let mut frame = Canvas::new(80, 24);
        view.draw(&mut frame).unwrap();
        assert!(frame.ansi().contains(faces::SELECTED_LINE.ansi));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn visible_lines_skip_nested_folds_without_allocating_per_line() {
        let symbols = vec![
            Symbol {
                line: 2,
                end_line: 100_000,
                depth: 0,
                label: "outer".into(),
                qualified: "outer".into(),
                ..Symbol::default()
            },
            Symbol {
                line: 50,
                end_line: 80,
                depth: 1,
                label: "inner".into(),
                qualified: "outer / inner".into(),
                ..Symbol::default()
            },
        ];
        let folded = HashSet::from([0, 1]);
        let visible = VisibleLines::rebuild(100_010, &symbols, &folded, None);
        assert_eq!(visible.spans.len(), 2);
        assert_eq!(visible.len, 12);
        assert_eq!(visible.line_at(0), Some(1));
        assert_eq!(visible.line_at(1), Some(2));
        assert_eq!(visible.line_at(2), Some(100_001));
        assert_eq!(visible.row_of(50), None);
        assert_eq!(visible.nearest(50), Some(2));
        let zoomed = VisibleLines::rebuild(100_010, &symbols, &HashSet::new(), Some(1));
        assert_eq!(zoomed.line_at(0), Some(50));
        assert_eq!(zoomed.line_at(30), Some(80));
        assert_eq!(zoomed.line_at(31), None);
    }

    #[test]
    fn source_folds_and_zooms_use_symbol_ranges_in_supported_languages() {
        let cases = [
            ("rs", "fn first() {\n    let x = 1;\n}\nfn second() {}\n"),
            (
                "py",
                "def first():\n    x = 1\n    return x\ndef second():\n    pass\n",
            ),
            (
                "js",
                "function first() {\n  const x = 1;\n}\nfunction second() {}\n",
            ),
            (
                "ts",
                "function first() {\n  const x = 1;\n}\nfunction second() {}\n",
            ),
            (
                "tsx",
                "function first() {\n  const x = <span />;\n}\nfunction second() {}\n",
            ),
            (
                "go",
                "package main\nfunc first() {\n  x := 1\n  _ = x\n}\nfunc second() {}\n",
            ),
        ];
        for (extension, contents) in cases {
            let path = std::env::temp_dir().join(format!(
                "ov-fold-{}-{extension}.{extension}",
                std::process::id()
            ));
            std::fs::write(&path, contents).unwrap();
            let link = FileLink {
                path: path.clone(),
                revision: None,
                line: Some(1),
                search: None,
                column: None,
            };
            let mut view = SourceView::open(&link, 80, 10).unwrap();
            view.wait_for_outline();
            assert!(view.outline_ready, "{extension}");
            let first = view
                .outline
                .iter()
                .position(|symbol| symbol.label.contains("first"))
                .unwrap();
            let symbol = view.outline[first].clone();
            assert!(symbol.end_line > symbol.line, "{extension}: {symbol:?}");
            let full = view.visible.len;
            view.go_to(symbol.line + 1);
            view.set_fold(first, Some(true));
            assert_eq!(view.point, symbol.line, "{extension}");
            assert!(view.visible.len < full, "{extension}");
            assert!(
                view.visible.row_of(symbol.line + 1).is_none(),
                "{extension}"
            );
            view.set_fold(first, Some(false));
            assert_eq!(view.visible.len, full, "{extension}");
            view.zoom_to(first);
            assert_eq!(view.visible.line_at(0), Some(symbol.line), "{extension}");
            assert!(view.visible.len < full, "{extension}");
            view.widen_zoom();
            assert_eq!(view.visible.len, full, "{extension}");
            std::fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn source_enter_does_not_fold_and_zoom_still_widens_without_hidden_chunks() {
        let path = std::env::temp_dir().join(format!("ov-source-fold-{}.rs", std::process::id()));
        let mut contents = String::from("fn first() {\n");
        for line in 0..300 {
            contents.push_str(&format!("    let item_{line} = {line};\n"));
        }
        contents.push_str("}\nfn second() {}\n");
        std::fs::write(&path, contents).unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: Some(1),
            search: None,
            column: None,
        };
        let mut view = SourceView::open(&link, 80, 10).unwrap();
        view.wait_for_outline();
        assert!(view.outline_ready);
        let key = |code| Event::Key(KeyEvent::new(code, KeyModifiers::NONE));
        view.handle(key(KeyCode::Enter));
        view.wait_for_search_work();
        assert!(view.folded.is_empty());
        assert_eq!(view.visible.line_at(1), Some(2));
        view.set_fold(0, None);
        assert!(view.folded.contains(&0));
        assert_eq!(view.visible.line_at(1), Some(303));
        assert!(
            !view.pending.contains(&1),
            "the folded middle chunk was not requested"
        );
        view.set_fold(0, Some(false));
        assert!(view.folded.is_empty());
        let toggle = Command::NarrowToSubtreeToggle;
        narrowing::run(&mut view, toggle).unwrap();
        assert_eq!(view.zoom, Some(0));
        assert_eq!(view.visible.line_at(view.visible.len - 1), Some(302));
        view.handle(key(KeyCode::Char('G')));
        view.wait_for_search_work();
        assert_eq!(view.point, 302);
        view.handle(key(KeyCode::Char('g')));
        view.wait_for_search_work();
        assert_eq!(view.point, 1);
        // Narrowed, the toggle widens.
        narrowing::run(&mut view, toggle).unwrap();
        assert_eq!(view.zoom, None);
        assert_eq!(view.visible.line_at(view.visible.len - 1), Some(303));
        // From the symbol tree: the selected symbol, then widen.
        view.handle(key(KeyCode::Char('t')));
        view.wait_for_search_work();
        if !view.tree_only() {
            view.handle(key(KeyCode::Char('t')));
            view.wait_for_search_work();
        }
        narrowing::run(&mut view, toggle).unwrap();
        assert!(!view.tree_only());
        assert_eq!(view.zoom, Some(0));
        super::super::window::focus_companion(&mut view, true, false);
        assert!(view.tree_only());
        narrowing::run(&mut view, toggle).unwrap();
        assert!(!view.tree_only());
        assert_eq!(view.zoom, None);
        narrowing::run(&mut view, Command::NarrowToSubtree).unwrap();
        assert_eq!(view.zoom, Some(0));
        narrowing::run(&mut view, Command::Widen).unwrap();
        assert_eq!(view.zoom, None);
        // `w` from the symbol tree widens and leaves it.
        narrowing::run(&mut view, toggle).unwrap();
        super::super::window::focus_companion(&mut view, true, false);
        narrowing::run(&mut view, Command::Widen).unwrap();
        assert!(!view.tree_only());
        assert_eq!(view.zoom, None);
        // `z` and `w` are commands now: the view does not read the keys.
        view.handle(key(KeyCode::Char('z')));
        view.wait_for_search_work();
        assert_eq!(view.zoom, None);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn highlighted_chunk_has_one_row_per_source_line() {
        let source = (1..=260)
            .map(|i| format!("let line_{i} = {i};\n"))
            .collect::<String>();
        let rows =
            highlight::highlight_lines(source.as_bytes(), Path::new("example.rs"), 129, 256, false)
                .unwrap()
                .rows;
        assert_eq!(rows.len(), 128);
        assert!(
            rows[0].contains("\x1b[38;2;"),
            "rows must carry syntax colors"
        );
        assert!(ov_text::strip_ansi(&rows[0])
            .trim_start()
            .starts_with("let line_129"));
        assert!(ov_text::strip_ansi(&rows[127]).contains("line_256"));

        let fixture = include_str!("../../examples/link-test/source.rs");
        let total = fixture.lines().count();
        let rows =
            highlight::highlight_lines(fixture.as_bytes(), Path::new("source.rs"), 1, total, false)
                .unwrap()
                .rows;
        assert_eq!(rows.len(), total, "rows must match raw source lines");
    }

    #[test]
    fn source_link_opens_at_target_and_loads_visible_chunk() {
        let path = std::env::temp_dir()
            .join(format!(
                "ov-embedded-source-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos(),
            ))
            .with_extension("rs");
        let source = (1..=300)
            .map(|i| format!("let item_{i} = {i};\n"))
            .collect::<String>();
        std::fs::write(&path, source).unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: Some(200),
            search: None,
            column: None,
        };
        let mut view = SourceView::open(&link, 80, 24).unwrap();
        assert_eq!(view.point, 200);
        view.wait_until("the worker's results", |view| !view.waiting());
        assert!(!view.waiting());
        let mut frame = Canvas::new(200, 60);
        view.draw(&mut frame).unwrap();
        let frame = frame.ansi();
        assert!(frame.contains("item_200"));
        assert!(!frame.contains("\x1b[48;2;38;38;38m"));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn source_links_resolve_nested_rust_symbols_to_declarations() {
        use crate::test_fixtures::{fixture, FixtureDir};
        let dir = FixtureDir::new(&[
            fixture!("examples/link-test/links.org"),
            fixture!("examples/link-test/source.rs"),
        ]);
        let fixture = dir.path().join("examples/link-test/links.org");
        let source = std::fs::read_to_string(fixture.with_file_name("source.rs")).unwrap();
        for (target, declaration) in [
            ("file:source.rs::*source_marker", "pub fn source_marker"),
            (
                "file:source.rs::symbol:graph/algorithms/shortest_route",
                "pub fn shortest_route",
            ),
            ("file:source.rs::symbol:protocol/decode", "pub fn decode"),
            (
                "file:source.rs::symbol:tests/frame_round_trip_and_truncation",
                "fn frame_round_trip_and_truncation",
            ),
        ] {
            let link = super::super::file_link_target(&fixture, target).unwrap();
            let mut view = SourceView::open(&link, 80, 24).unwrap();
            let expected = source
                .lines()
                .position(|line| line.contains(declaration))
                .unwrap()
                + 1;
            assert_eq!(view.point, expected, "{target}");
            view.record_link_landing();
            if target.contains("::symbol:") {
                let pulse = view.link_flash.as_ref().unwrap();
                assert_eq!(pulse.line, expected);
                assert_eq!(pulse.needle, declaration.split_whitespace().last().unwrap());
                if target.contains("frame_round_trip_and_truncation") {
                    view.landing_target = Some("/frame_.*truncation/".to_owned());
                    view.record_link_landing();
                    assert_eq!(
                        view.link_flash.as_ref().unwrap().needle,
                        "frame_round_trip_and_truncation"
                    );
                    view.landing_target = None;
                    view.record_link_landing();
                    assert_eq!(view.link_flash.as_ref().unwrap().needle, "");
                }
            }
        }
    }

    #[test]
    fn structural_link_skips_earlier_text_mentions() {
        let path = std::env::temp_dir()
            .join(format!("ov-source-symbol-{}", std::process::id()))
            .with_extension("rs");
        std::fs::write(&path, "// run is mentioned here\nmod api { fn run() {} }\n").unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: None,
            search: Some("symbol:api/run".to_owned()),
            column: None,
        };
        assert_eq!(SourceView::open(&link, 80, 24).unwrap().point, 2);
        std::fs::remove_file(path).unwrap();
    }

    /// The startup view `--zoom --jump TARGET` opens on `source`, or its
    /// error.
    fn open_zoomed(
        name: &str,
        extension: &str,
        source: &str,
        target: crate::navigation_target::JumpTarget,
    ) -> Result<SourceView, String> {
        let path = std::env::temp_dir()
            .join(format!("ov-zoom-{name}-{}", std::process::id()))
            .with_extension(extension);
        std::fs::write(&path, source).unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: None,
            search: None,
            column: None,
        };
        let opened =
            super::super::async_open::prepare_initial_source(link, Some(target), None, 80, 24)
                .wait_result();
        std::fs::remove_file(path).unwrap();
        opened
    }

    #[test]
    fn startup_source_location_keeps_exact_unicode_byte_on_wrapped_line() {
        let source = "fn first() {}\r\nlet text = \"café and more words after the wrap\";\r\n";
        let path = std::env::temp_dir()
            .join(format!("ov-source-location-{}", std::process::id()))
            .with_extension("rs");
        std::fs::write(&path, source).unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: None,
            search: None,
            column: None,
        };
        let view =
            super::super::async_open::prepare_initial_source(link, None, Some((2, 20)), 16, 12)
                .wait_result()
                .unwrap();
        std::fs::remove_file(path).unwrap();
        let expected = view.buffer.resource.byte_at_line_column(2, 20).unwrap();
        assert_eq!(view.source_point().unwrap().byte(), expected);
        assert_eq!(view.point, 2);
    }

    #[test]
    fn startup_zoom_narrows_to_the_printed_selection() {
        use crate::navigation_target::JumpTarget;
        let nested = "fn outer() {\n    fn inner() {\n        let x = 1;\n    }\n    let after_inner = 2;\n}\n\nfn tail() {}";
        // A line in the outer body after the inner function narrows to the
        // outer function's own lines, with original line numbers.
        let mut view = open_zoomed("outer", "rs", nested, JumpTarget::Line(5)).unwrap();
        let (point, _, _, zoom) = view.view_state();
        assert_eq!((point, zoom), (1, Some(0)));
        assert_eq!(view.visible.len, 6);
        assert!(view.buffer.marks.snapshot().is_empty());
        view.widen_zoom();
        assert_eq!(view.visible.len, 8);
        let view = open_zoomed("inner", "rs", nested, JumpTarget::Heading("inner".into())).unwrap();
        assert_eq!(view.view_state().0, 2);
        assert_eq!(view.visible.len, 3);
        // A line in no symbol, the preamble included, is an error naming it.
        let gap = "// preamble\n\nfn first() {\n}\n\n// OUTSIDE\nfn second() {}\n";
        for line in [1, 5, 6] {
            let error = open_zoomed("gap", "rs", gap, JumpTarget::Line(line))
                .err()
                .unwrap();
            assert_eq!(error, format!("line {line} is inside no source symbol"));
        }
        let error = open_zoomed(
            "python",
            "py",
            "x = 1\n",
            JumpTarget::Heading("nope".into()),
        )
        .err()
        .unwrap();
        assert!(error.contains("\"nope\" not found"), "{error}");
        let error = open_zoomed("text", "txt", "plain\n", JumpTarget::Line(1))
            .err()
            .unwrap();
        assert!(error.contains("source narrowing is unavailable"), "{error}");
    }

    #[test]
    fn startup_heading_zoom_narrows_before_the_outline_and_keeps_it() {
        use crate::navigation_target::JumpTarget;
        let source = "//! inner is named here first.\nfn outer() {}\n#[cfg(test)]\nmod tests {\n    fn inner() {\n        let x = \"inner\";\n    }\n}\nfn tail() {}\n";
        let mut view =
            open_zoomed("pending", "rs", source, JumpTarget::Heading("inner".into())).unwrap();
        // Narrowed from the items around the name, whether or not the
        // whole outline has landed yet.
        assert_eq!(view.view_state().0, 5);
        assert_eq!(view.visible.len, 3);
        assert!(view.narrowed());
        view.wait_for_outline();
        let zoom = view.zoom.expect("the outline's own symbol is zoomed");
        assert!(view.zoom_pending.is_none());
        assert_eq!(view.buffer.outline[zoom].qualified, "mod tests / fn inner");
        assert_eq!(view.visible.len, 3);
        view.widen_zoom();
        assert_eq!(view.visible.len, 9);
        let error = open_zoomed(
            "dup",
            "rs",
            "mod a { fn run() {} }\nmod b { fn run() {} }\n",
            JumpTarget::Heading("run".into()),
        )
        .err()
        .unwrap();
        assert!(error.contains("ambiguous"), "{error}");
    }

    #[test]
    fn settled_source_admission_skips_demand_scans_and_result_collection() {
        use buffer::{PickerPanel, StyledRows};
        let source: String = (0..400)
            .map(|row| format!("fn source_item_{row}() {{}}\n"))
            .collect();
        for preview in [false, true] {
            let (mut view, path) = open_ready(
                &format!("settled-source-admission-{preview}"),
                "rs",
                &source,
                None,
            );
            view.resize(170, 48);
            if preview {
                view.suspend_highlighting();
                view.set_picker(Some(buffer::PickerRows {
                    contents_only: true,
                    rows: 10,
                    current_line: false,
                }));
                view.resume_highlighting();
            }
            view.wait_for_frame_fixture();
            for _ in 0..3 {
                view.visible_rows_styled();
                view.poll();
            }
            let entries = view.preparation_entries;
            let scans = view.request_scans;
            let readiness = view.source_result_readiness();
            assert_eq!(readiness.0, readiness.1);
            assert_eq!(view.optional_work(), 0);
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                for _ in 0..100 {
                    assert!(view.visible_rows_styled());
                    assert!(view.visible_rows_styled());
                    assert!(!view.poll());
                    assert_eq!(view.source_result_readiness(), readiness);
                }
            });
            assert_eq!(allocations, 0);
            assert_eq!(view.preparation_entries, entries);
            assert_eq!(view.request_scans, scans);
            if preview {
                view.top = CHUNK;
                view.request_visible();
                assert_ne!(view.optional_work() & SOURCE_DEMAND_DIRTY, 0);
                view.wait_until("changed visible demand", SourceView::first_viewport_ready);
                assert!(view.request_scans > scans);
            }
            fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn late_source_publication_arms_collection_after_settled_admission() {
        let (mut view, path) = open_ready(
            "source-publication-admission",
            "rs",
            "fn first() {}\nfn second() {}\n",
            None,
        );
        view.wait_for_frame_fixture();
        for _ in 0..3 {
            view.poll();
        }
        let published = view.source_result_readiness();
        let entries = view.preparation_entries;
        let paint = view.paint_revision;
        let result = HighlightResult::Chunk {
            epoch: view.highlight_epoch,
            chunk: 0,
            visible: None,
            rows: Ok(view.cache[&0].clone()),
            typed: None,
            syntax: view.worker_setup.syntax,
            approximate: false,
        };
        let gate = view.request.gate_fixture_publication(result);
        for _ in 0..100 {
            assert!(!view.poll());
        }
        assert_eq!(view.preparation_entries, entries);
        assert_eq!(view.source_result_readiness(), published);
        // This is the pacing boundary: a result published after the first
        // readiness observation must still be admitted before the next frame.
        drop(gate);
        view.request.wait_fixture_idle(|| {});
        let (committed, consumed) = view.source_result_readiness();
        assert_ne!(committed, consumed);
        assert_ne!(view.optional_work() & SOURCE_RESULTS_DIRTY, 0);
        assert!(buffer::StyledRows::visible_rows_styled(&mut view));
        assert!(view.paint_revision > paint);
        assert_eq!(view.source_result_readiness(), (committed, committed));
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn bounded_subscriber_drain_does_not_acknowledge_its_remaining_records() {
        let (mut view, path) =
            open_ready("source-bounded-publication", "rs", "fn first() {}\n", None);
        view.wait_for_frame_fixture();
        for _ in 0..3 {
            view.poll();
        }
        let result = HighlightResult::Chunk {
            epoch: view.highlight_epoch,
            chunk: 0,
            visible: None,
            rows: Ok(view.cache[&0].clone()),
            typed: None,
            syntax: view.worker_setup.syntax,
            approximate: false,
        };
        for _ in 0..=MAX_RESULTS_PER_POLL {
            drop(view.request.gate_fixture_publication(result.clone()));
            view.request.wait_fixture_idle(|| {});
        }
        let (committed, consumed) = view.source_result_readiness();
        assert_ne!(committed, consumed);
        assert!(view.poll());
        assert!(view.results_backlog);
        assert_eq!(view.source_result_readiness(), (committed, consumed));
        assert_ne!(view.optional_work() & SOURCE_RESULTS_DIRTY, 0);
        assert!(view.poll());
        assert!(!view.results_backlog);
        assert_eq!(view.source_result_readiness(), (committed, committed));
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn source_generation_is_published_before_waking_and_includes_cache_results() {
        let publications = AtomicU64::new(0);
        let (send, receive) = crate::worker::ui_channel(crate::wake::SOURCE_RESULTS);
        assert!(publish_highlight_result_recorded(
            &send,
            1,
            true,
            &mut || {
                assert_eq!(publications.load(Ordering::Acquire), 1);
                assert_eq!(receive.try_recv(), Ok(1));
            },
            Some(&publications),
        ));
        let mut unexpected_wake = || panic!("quiet or failed publication woke");
        assert!(publish_highlight_result_recorded(
            &send,
            2,
            false,
            &mut unexpected_wake,
            Some(&publications),
        ));
        assert_eq!(publications.load(Ordering::Acquire), 2);
        assert_eq!(receive.try_recv(), Ok(2));
        drop(receive);
        assert!(!publish_highlight_result_recorded(
            &send,
            3,
            true,
            &mut unexpected_wake,
            Some(&publications),
        ));
        assert_eq!(publications.load(Ordering::Acquire), 2);
    }

    #[test]
    fn source_worker_unwind_keeps_disconnect_collection_armed() {
        let publications = Arc::new(AtomicU64::new(0));
        let (send, receive) = mpsc::channel::<()>();
        let stopped = std::panic::catch_unwind({
            let publications = publications.clone();
            move || {
                let _completion = SourcePublicationEnd(Some(publications));
                let _sender = send;
                panic!("scripted source worker failure");
            }
        });
        assert!(stopped.is_err());
        assert_eq!(publications.load(Ordering::Acquire), 1);
        assert_eq!(receive.try_recv(), Err(mpsc::TryRecvError::Disconnected));
    }

    #[test]
    fn demand_after_worker_failure_adopts_plain_rows_without_another_publication() {
        let (mut view, path) = open_ready(
            "source-after-worker-failure",
            "rs",
            "fn first() {}\nfn second() {}\n",
            None,
        );
        view.wait_for_frame_fixture();
        let worker = view.highlight_worker_token();
        view.request.stop_fixture_worker();
        // The existing token is held through worker teardown, after the sender
        // closes and the unwind publication is recorded. No sleep races a job.
        while worker.strong_count() > 1 {
            thread::yield_now();
        }
        view.poll();
        assert!(view.request.disconnected());
        view.suspend_highlighting();
        view.resume_highlighting();
        assert!(view.poll());
        assert!(view.pending.is_empty());
        assert!(!view.waiting());
        assert!(view.first_viewport_ready());
        assert!(view.error.as_ref().unwrap().contains("showing plain text"));
        fs::remove_file(path).unwrap();
    }

    /// Source work admitted by an otherwise idle pass: styling before and
    /// after composition, then ordinary result collection. Setup, rendering,
    /// terminal waiting and unrelated optional owners are excluded.
    #[test]
    #[ignore = "manual pinned source idle-pass instruction measurement"]
    fn source_idle_pass_profile() {
        use std::hint::black_box;
        // Retention removes its build worktree; run from a checkout containing
        // the committed fixture instead of embedding the transient build path.
        let path = std::env::current_dir().unwrap().join("src/cli.rs");
        let link = FileLink {
            path,
            revision: None,
            line: None,
            search: None,
            column: None,
        };
        for visible in [false, true] {
            let picker = visible.then_some(buffer::PickerRows {
                contents_only: true,
                rows: 10,
                current_line: false,
            });
            let mut view =
                SourceView::open_in_window(&link, &crate::mode::RUST_MODE, 170, 48, picker)
                    .unwrap();
            // Preview construction deliberately defers outline work. This
            // fixture settles it explicitly without changing Visible demand.
            view.start_outline();
            view.wait_for_frame_fixture();
            let now = Instant::now();
            let mut since = None;
            let mut pass = || {
                black_box(buffer::hold_for_styling(
                    black_box(&mut view),
                    &mut since,
                    now,
                ));
                black_box(buffer::hold_for_styling(
                    black_box(&mut view),
                    &mut since,
                    now,
                ));
                black_box(view.poll());
            };
            for _ in 0..100 {
                pass();
            }
            for sample in 0..3 {
                let (_, small) = crate::directory::profile_harness::sample(|| {
                    for _ in 0..10_000 {
                        pass();
                    }
                });
                let (_, large) = crate::directory::profile_harness::sample(|| {
                    for _ in 0..20_000 {
                        pass();
                    }
                });
                let instructions = large.instructions.unwrap() - small.instructions.unwrap();
                println!(
                    "source_idle_pass visible={visible} sample={sample} instructions_per_pass={} allocations_per_pass={}",
                    instructions as f64 / 10_000.0,
                    large.allocations.saturating_sub(small.allocations) as f64 / 10_000.0
                );
            }
        }
    }

    #[test]
    fn outline_terminal_failures_preserve_source_and_resolve_colours() {
        use buffer::PickerPanel;
        for failure in 0..3 {
            let source = "fn preserved() { let number = 42; }\n".repeat(100);
            let fixture =
                crate::test_fixtures::FixtureDir::new(&[("failure.rs", source.as_bytes())]);
            let path = fixture.path().join("failure.rs");
            let link = FileLink {
                path: path.clone(),
                revision: None,
                line: None,
                search: None,
                column: None,
            };
            let mut view = SourceView::open_in_window(
                &link,
                &crate::mode::RUST_MODE,
                100,
                30,
                Some(buffer::PickerRows {
                    contents_only: true,
                    rows: 15,
                    current_line: false,
                }),
            )
            .unwrap();
            assert!(!view.outline_ready);
            match failure {
                0 => WorkerJob::<()>::fail_next_start_for_test(),
                n => service::OUTLINE_FAILURE.set(n),
            }
            view.start_outline();
            view.request.wait_outline_job_for_test();
            view.request.wait_fixture_idle(|| {});
            // A terminal outline must be collected even after all syntax
            // publications have already been acknowledged.
            view.source_dirty = 0;
            view.publication_seen = view.request.publication_generation();
            view.poll();
            assert!(view.outline_ready, "terminal job left the outline pending");
            // Reload must observe the already-published error in its first
            // ordinary poll; no timeout or scheduling-dependent sleep is needed.
            let error = reload::ready_outline(&mut view, &WorkerPermit::for_test()).unwrap_err();
            let expected = match failure {
                0 => "Could not start Source outline worker: scripted start failure",
                1 => "scripted outline error",
                _ => "scripted outline panic",
            };
            assert!(error.contains(expected), "{error}");
            assert!(view.outline_ready);
            assert_eq!(view.tree_unavailable_message(), Some(error.as_str()));
            view.named_input_command(super::super::keymap::Command::ToggleTree);
            assert_eq!(view.echo_message(), Some(error.as_str()));
            view.set_picker(None);
            view.wait_until("exact syntax after outline failure", |view| {
                view.first_viewport_ready() && !view.waiting() && view.approximate.is_empty()
            });
            assert!(view.row_styled(1));
            assert!(ov_text::strip_ansi(&view.cache[&0][0]).contains("fn preserved()"));
            let mut peer = view.attached_view(54, 30);
            peer.poll();
            assert_eq!(peer.tree_unavailable_message(), Some(error.as_str()));
        }
    }

    fn open_ready(
        name: &str,
        extension: &str,
        source: &str,
        line: Option<usize>,
    ) -> (SourceView, PathBuf) {
        let path = std::env::temp_dir()
            .join(format!("ov-{name}-{}", std::process::id()))
            .with_extension(extension);
        std::fs::write(&path, source).unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line,
            search: None,
            column: None,
        };
        let mut view = SourceView::open(&link, 80, 24).unwrap();
        view.wait_for_outline();
        assert!(view.outline_ready);
        (view, path)
    }

    fn key(view: &mut SourceView, code: KeyCode, modifiers: KeyModifiers) {
        view.handle(Event::Key(KeyEvent::new(code, modifiers)));
        view.wait_for_search_work();
    }

    /// Rust with a short function (`short`, two lines) and a long one
    /// (`long`, taller than any window) between filler, and in the symbol
    /// tree a function (`leaf`) and a module (`many`) whose methods fill
    /// more than the tree's window, both away from its ends.
    fn jump_source() -> String {
        let filler = |name: &str| format!("fn {name}() {{\n{}}}\n", "    let x = 1;\n".repeat(40));
        let many: String = (0..40)
            .map(|index| format!("    fn method{index}() {{}}\n"))
            .collect();
        format!(
            "{}{}fn short() {{\n}}\nfn long() {{\n{}}}\nfn leaf() {{}}\n{}mod many {{\n{many}}}\n{}",
            (0..20)
                .map(|index| format!("fn top{index}() {{}}\n"))
                .collect::<String>(),
            filler("before"),
            "    let y = 2;\n".repeat(60),
            filler("middle"),
            filler("after"),
        )
    }

    /// The line of the first source line starting with `prefix`.
    fn line_starting(source: &str, prefix: &str) -> usize {
        source
            .lines()
            .position(|line| line.starts_with(prefix))
            .unwrap()
            + 1
    }

    /// Where the placement rule puts a symbol: centred when it fits
    /// (`fits`), else one fifth down, in a window `rows` tall.
    fn placed_row(rows: usize, fits: bool) -> usize {
        if fits {
            rows / 2
        } else {
            rows / 5
        }
    }

    fn assert_placed(view: &SourceView, line: usize, fits: bool) {
        assert_eq!(view.point, line);
        // Below the top of the file the header covers the first logical row.
        assert_eq!(
            view.visible_row() - view.frame_layout().content_top(view.top),
            placed_row(view.viewport(), fits),
            "line {line}"
        );
    }

    #[test]
    fn a_source_link_centres_a_short_symbol_and_puts_a_long_one_one_fifth_down() {
        let source = jump_source();
        let (mut view, path) = open_ready("jump-link", "rs", &source, None);
        for (prefix, fits) in [("fn short", true), ("fn long", false)] {
            let line = line_starting(&source, prefix);
            view.land_on_link(line, None, None);
            assert_placed(&view, line, fits);
        }
        // A line inside a symbol is centred.
        view.land_on_link(line_starting(&source, "fn long") + 30, None, None);
        assert_placed(&view, line_starting(&source, "fn long") + 30, true);
        std::fs::remove_file(path).unwrap();
        // A file opened at the symbol is placed by the same rule.
        let line = line_starting(&source, "fn long");
        let (view, path) = open_ready("jump-open", "rs", &source, Some(line));
        assert_placed(&view, line, false);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn sibling_motion_in_a_source_view_places_by_the_jump_rule() {
        let source = jump_source();
        let (mut view, path) = open_ready("jump-sibling", "rs", &source, None);
        let short = line_starting(&source, "fn short");
        let long = line_starting(&source, "fn long");
        view.land_on_link(short, None, None);
        key(&mut view, KeyCode::Char('l'), KeyModifiers::NONE);
        assert_placed(&view, long, false);
        key(&mut view, KeyCode::Char('h'), KeyModifiers::NONE);
        assert_placed(&view, short, true);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_source_jump_before_the_outline_arrives_is_placed_again_when_it_does() {
        let source = jump_source();
        let line = line_starting(&source, "fn long");
        let (mut view, path) = open_ready("jump-early", "rs", &source, None);
        // The symbols as the background parse hands them over, taken back
        // so the jump comes first.
        let outline = PreparedOutline {
            symbols: std::mem::take(&mut view.outline),
            parents: std::mem::take(&mut view.outline_parents),
            at_line: std::mem::take(&mut view.outline_at_line),
        };
        view.outline_ready = false;
        view.land_on_link(line, None, None);
        // With no symbols yet the line is one row: centred.
        assert_placed(&view, line, true);
        view.install_outline(outline);
        assert_placed(&view, line, false);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn source_symbol_search_places_its_match_by_the_jump_rule() {
        let source = jump_source();
        for (query, prefix, fits) in [("short", "fn short", true), ("long", "fn long", false)] {
            let (mut view, path) = open_ready("jump-mt", "rs", &source, Some(1));
            key(&mut view, KeyCode::Char('t'), KeyModifiers::ALT);
            for ch in query.chars() {
                key(&mut view, KeyCode::Char(ch), KeyModifiers::NONE);
            }
            assert_placed(&view, line_starting(&source, prefix), fits);
            std::fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn source_mark_landing_places_it_by_the_jump_rule() {
        use super::super::buffer::LandOnMark;
        let source = jump_source();
        let (mut view, path) = open_ready("jump-mark", "rs", &source, None);
        for (prefix, fits) in [("fn short", true), ("fn long", false)] {
            let line = line_starting(&source, prefix);
            let mark = FileMark::source(
                &path,
                None,
                SourceMark {
                    exact: None,
                    line,
                    column: 1,
                    screen_offset: 0,
                },
            );
            assert!(view.land_on_mark(&mark));
            assert_placed(&view, line, fits);
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn symbol_tree_search_places_its_match_by_the_jump_rule() {
        let source = jump_source();
        for (query, label, fits) in [("leaf", "fn leaf", true), ("many", "mod many", false)] {
            let (mut view, path) = open_ready("jump-tree", "rs", &source, Some(1));
            key(&mut view, KeyCode::Char('t'), KeyModifiers::NONE);
            if !view.tree_only() {
                key(&mut view, KeyCode::Char('t'), KeyModifiers::NONE);
            }
            key(&mut view, KeyCode::Char('s'), KeyModifiers::CONTROL);
            for ch in query.chars() {
                key(&mut view, KeyCode::Char(ch), KeyModifiers::NONE);
            }
            assert_eq!(view.outline[view.tree.cursor].label, label);
            assert_eq!(
                view.tree.cursor - view.tree.top,
                placed_row(view.tree_rows(), fits),
                "{query}"
            );
            std::fs::remove_file(path).unwrap();
        }
    }

    /// Rust and plain text source views draw point's row through the one
    /// highlight: the first content cell takes the line face once point
    /// moves, the row's text is unchanged, and a search swaps in the source
    /// search face.
    #[test]
    fn source_views_draw_one_current_line() {
        use super::super::current_line::cell_background;
        for (name, extension, source) in [
            (
                "line-rust",
                "rs",
                "fn first() {}\nfn second() {}\nfn third() {}\n",
            ),
            ("line-text", "txt", "first line\nsecond line\nthird line\n"),
        ] {
            let (mut view, path) = open_ready(name, extension, source, None);
            let draw = |view: &mut SourceView| {
                let mut frame = Canvas::new(80, 24);
                view.draw(&mut frame).unwrap();
                frame
            };
            let frame = draw(&mut view);
            // No header row at the top of the file: row 1 draws line 2.
            assert_eq!(cell_background(&frame, 0, 0), None, "{extension}");
            let before = frame.row_text(1);
            view.go_to(2);
            let frame = draw(&mut view);
            assert_eq!(frame.row_text(1), before, "{extension}: text unchanged");
            assert_eq!(cell_background(&frame, 1, 0), faces::SELECTED_LINE.bg);
            for x in [1, 78, 79] {
                assert_eq!(
                    cell_background(&frame, 1, x),
                    None,
                    "{extension}: column {x}"
                );
            }
            assert_eq!(cell_background(&frame, 0, 0), None, "{extension}");
            key(&mut view, KeyCode::Char('/'), KeyModifiers::NONE);
            assert!(view.search().is_some(), "{extension}");
            let frame = draw(&mut view);
            assert_eq!(
                cell_background(&frame, 1, 0),
                faces::SEARCH_SELECTED_RESULT.bg,
                "{extension}: searching"
            );
            assert_eq!(
                cell_background(&frame, 1, 78),
                faces::SEARCH_SELECTED_RESULT.bg
            );
            std::fs::remove_file(path).unwrap();
        }
    }

    /// The symbol tree's selected row takes the tree's line face, and the
    /// tree search face while a tree search runs.
    #[test]
    fn source_tree_selection_uses_the_tree_line() {
        use super::super::current_line::cell_background;
        let source = "fn first() {}\nfn second() {}\n";
        let (mut view, path) = open_ready("line-tree", "rs", source, None);
        view.set_tree_only(true);
        let mut frame = Canvas::new(80, 24);
        view.draw(&mut frame).unwrap();
        let row = 1 + view.tree.cursor - view.tree.top;
        assert_eq!(cell_background(&frame, row, 0), faces::SELECTED_LINE.bg);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn alt_arrows_fold_and_unfold_every_nested_symbol() {
        let source = "impl Thing {\n    fn a() {\n        let x = 1;\n    }\n    fn b() {\n        let y = 2;\n    }\n}\nfn lone() {\n    let z = 3;\n}\n";
        let (mut view, path) = open_ready("child-folds", "rs", source, Some(1));
        let lines: Vec<_> = view.outline.iter().map(|symbol| symbol.line).collect();
        assert_eq!(lines, [1, 2, 5, 9]);
        let visible = |view: &SourceView| {
            (0..view.visible.len)
                .filter_map(|row| view.visible.line_at(row))
                .collect::<Vec<_>>()
        };
        // On the impl: both methods fold, the impl stays open.
        key(&mut view, KeyCode::Right, KeyModifiers::ALT);
        assert_eq!(view.folded, HashSet::from([1, 2]));
        assert_eq!(visible(&view), [1, 2, 5, 8, 9, 10, 11]);
        key(&mut view, KeyCode::Left, KeyModifiers::ALT);
        assert!(view.folded.is_empty());
        // Inside a method, which has nothing nested in it.
        view.jump_to(3);
        key(&mut view, KeyCode::Right, KeyModifiers::ALT);
        assert!(view.folded.is_empty());
        assert_eq!(view.echo_message(), Some("No nested symbols"));
        // A top-level symbol with nothing nested applies to the whole file.
        view.jump_to(10);
        key(&mut view, KeyCode::Right, KeyModifiers::ALT);
        assert_eq!(view.folded, HashSet::from([0, 1, 2, 3]));
        assert_eq!(visible(&view), [1, 9]);
        assert_eq!(view.point, 9);
        key(&mut view, KeyCode::Left, KeyModifiers::ALT);
        assert!(view.folded.is_empty());
        // Plain arrows still fold and unfold only the symbol at point.
        key(&mut view, KeyCode::Left, KeyModifiers::NONE);
        assert_eq!(view.folded, HashSet::from([3]));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn folding_an_ancestor_of_the_zoom_keeps_the_zoomed_lines() {
        let symbols = vec![
            Symbol {
                line: 1,
                end_line: 100,
                ..Symbol::default()
            },
            Symbol {
                line: 10,
                end_line: 20,
                depth: 1,
                ..Symbol::default()
            },
        ];
        let visible = VisibleLines::rebuild(100, &symbols, &HashSet::from([0]), Some(1));
        assert_eq!(visible.len, 11);
        assert_eq!(visible.line_at(0), Some(10));
    }

    #[test]
    fn xref_point_bytes_count_invalid_runs_as_one_character() {
        // "a", a truncated three-byte sequence that lossy decoding shows as
        // one replacement character, "λ", "b": columns 1 to 4.
        let line = b"a\xe2\x82\xce\xbbb";
        assert_eq!(String::from_utf8_lossy(line).chars().count(), 4);
        assert_eq!(super::char_offset(line, 0), 0);
        assert_eq!(super::char_offset(line, 1), 1);
        assert_eq!(super::char_offset(line, 2), 3);
        assert_eq!(super::char_offset(line, 3), 5);
        assert_eq!(super::char_offset(line, 9), line.len());
        assert_eq!(super::char_offset(b"\tx", 1), 1);
    }

    #[test]
    fn click_columns_count_characters_through_tabs() {
        assert_eq!(char_column_at("\tlet x", &[], 3), 1);
        assert_eq!(char_column_at("\tlet x", &[], 8), 2);
        assert_eq!(char_column_at("\tlet x", &[], 12), 6);
        assert_eq!(char_column_at("\tlet x", &[], 40), 7);
        let (mut view, path) =
            open_ready("tab-column", "rs", "fn a() {\n\tlet value = 1;\n}\n", None);
        // No header row at the top of the file: screen row 1 is line 2.
        view.handle(Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 12,
            row: 1,
            modifiers: KeyModifiers::NONE,
        }));
        view.wait_for_search_work();
        assert_eq!(view.point, 2);
        // Display column 12 is the `v` of `value`, the sixth character.
        assert_eq!(view.editor_column(), 6);
        assert_eq!(view.xref_context().column, Some(6));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn tree_click_on_the_modeline_row_selects_nothing() {
        let source: String = (0..60).map(|i| format!("fn f{i}() {{}}\n")).collect();
        let (mut view, path) = open_ready("tree-modeline-click", "rs", &source, None);
        key(&mut view, KeyCode::Char('t'), KeyModifiers::NONE);
        if !view.tree_only() {
            key(&mut view, KeyCode::Char('t'), KeyModifiers::NONE);
        }
        assert!(view.tree_only());
        let selected = view.tree.cursor;
        let modeline = view.tree_rows() + 1;
        view.handle(Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 4,
            row: modeline as u16,
            modifiers: KeyModifiers::NONE,
        }));
        view.wait_for_search_work();
        assert_eq!(view.tree.cursor, selected);
        view.handle(Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 4,
            row: 3,
            modifiers: KeyModifiers::NONE,
        }));
        view.wait_for_search_work();
        assert_eq!(view.tree.cursor, view.tree.top + 2);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn tree_selects_the_symbol_the_header_shows() {
        let source = "fn outer() {\n    fn inner() {}\n    let x = 1;\n}\n";
        let (mut view, path) = open_ready("tree-current", "rs", source, Some(3));
        assert_eq!(
            view.outline[view.current_symbol_index().unwrap()].label,
            "fn outer"
        );
        key(&mut view, KeyCode::Char('t'), KeyModifiers::NONE);
        if !view.tree_only() {
            key(&mut view, KeyCode::Char('t'), KeyModifiers::NONE);
        }
        assert_eq!(view.outline[view.tree.cursor].label, "fn outer");
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn cancelled_previews_restore_folds_and_zoom() {
        let source = "fn first() {\n    let needle = 1;\n}\nfn second() {\n    let other = 2;\n}\n";
        let (mut view, path) = open_ready("preview-folds", "rs", source, Some(4));
        view.set_fold(0, Some(true));
        assert!(view.folded.contains(&0));
        let origin = (view.point, view.top);
        // Isearch into the folded body, then cancel.
        key(&mut view, KeyCode::Char('s'), KeyModifiers::CONTROL);
        for ch in "needle".chars() {
            key(&mut view, KeyCode::Char(ch), KeyModifiers::NONE);
        }
        assert_eq!(view.point, 2);
        assert!(!view.folded.contains(&0));
        key(&mut view, KeyCode::Esc, KeyModifiers::NONE);
        assert!(view.folded.contains(&0));
        assert_eq!((view.point, view.top), origin);
        // Imenu out of a zoom, then cancel.
        view.zoom_to(1);
        let origin = (view.point, view.top);
        key(&mut view, KeyCode::Char('t'), KeyModifiers::ALT);
        for ch in "first".chars() {
            key(&mut view, KeyCode::Char(ch), KeyModifiers::NONE);
        }
        assert_eq!(view.point, 1);
        assert_eq!(view.zoom, None);
        key(&mut view, KeyCode::Char('g'), KeyModifiers::CONTROL);
        assert_eq!(view.zoom, Some(1));
        assert!(view.folded.contains(&0));
        assert_eq!((view.point, view.top), origin);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn symbol_links_fall_back_to_text_and_still_open() {
        for (extension, search, line, notice) in [
            ("txt", "symbol:needle", 2, "no outline"),
            ("rs", "symbol:missing/needle", 2, "not found"),
            ("rs", "symbol:absent", 1, "not found"),
        ] {
            let path = std::env::temp_dir()
                .join(format!("ov-symbol-fallback-{}", std::process::id()))
                .with_extension(extension);
            std::fs::write(&path, "fn start() {}\n// needle here\n").unwrap();
            let link = FileLink {
                path: path.clone(),
                revision: None,
                line: None,
                search: Some(search.to_owned()),
                column: None,
            };
            let view = SourceView::open(&link, 80, 24).unwrap();
            assert_eq!(view.point, line, "{search}");
            assert!(view.echo_message().unwrap().contains(notice), "{search}");
            std::fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn imenu_picker_filters_nested_symbols_and_restores_on_cancel() {
        let path = std::env::temp_dir()
            .join(format!("ov-imenu-{}", std::process::id()))
            .with_extension("rs");
        std::fs::write(
            &path,
            "mod api {\n struct Item;\n impl Item { fn run(&self) {} }\n}\n",
        )
        .unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: Some(4),
            search: None,
            column: None,
        };
        let mut view = SourceView::open(&link, 80, 24).unwrap();
        view.wait_for_outline();
        assert!(view
            .outline
            .iter()
            .any(|symbol| symbol.depth > 0 && symbol.label.contains("run")));
        view.handle(Event::Key(crossterm::event::KeyEvent::new(
            KeyCode::Char('t'),
            KeyModifiers::ALT,
        )));
        view.wait_for_search_work();
        for c in "api run".chars() {
            view.handle(Event::Key(crossterm::event::KeyEvent::new(
                KeyCode::Char(c),
                KeyModifiers::NONE,
            )));
            view.wait_for_search_work();
        }
        assert_eq!(view.picker.as_ref().unwrap().matches.len(), 1);
        assert_eq!(view.point, 3);
        view.handle(Event::Key(crossterm::event::KeyEvent::new(
            KeyCode::Esc,
            KeyModifiers::NONE,
        )));
        view.wait_for_search_work();
        assert_eq!(view.point, 4);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn source_marks_support_back() {
        let path = std::env::temp_dir()
            .join(format!("ov-source-marks-{}", std::process::id()))
            .with_extension("rs");
        let source = (1..=40)
            .map(|line| format!("let item_{line} = {line};\n"))
            .collect::<String>();
        std::fs::write(&path, source).unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: Some(10),
            search: None,
            column: None,
        };
        let mut view = SourceView::open(&link, 80, 12).unwrap();
        let key = |code| Event::Key(crossterm::event::KeyEvent::new(code, KeyModifiers::NONE));
        view.handle(key(KeyCode::Char('g')));
        view.wait_for_search_work();
        view.handle(key(KeyCode::Char('G')));
        view.wait_for_search_work();
        assert_eq!(
            view.marks.iter().map(|mark| mark.line).collect::<Vec<_>>(),
            vec![10, 1]
        );
        // Back pops the view's own marks, newest first.
        view.handle(key(KeyCode::Char('b')));
        view.wait_for_search_work();
        assert_eq!(view.point, 1);
        assert_eq!(view.link_flash.as_ref().map(|pulse| pulse.line), Some(1));
        view.handle(key(KeyCode::Char('b')));
        view.wait_for_search_work();
        assert_eq!(view.point, 10);
        assert_eq!(view.link_flash.as_ref().map(|pulse| pulse.line), Some(10));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn source_link_marks_skip_landing_only_while_still_there() {
        let path = std::env::temp_dir()
            .join(format!("ov-source-link-marks-{}", std::process::id()))
            .with_extension("rs");
        std::fs::write(&path, "fn a() {}\nfn b() {}\nfn c() {}\n").unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: Some(1),
            search: Some("fn b()".into()),
            column: None,
        };
        let mut view = SourceView::open(&link, 80, 12).unwrap();
        let key = || {
            Event::Key(crossterm::event::KeyEvent::new(
                KeyCode::Char('b'),
                KeyModifiers::NONE,
            ))
        };
        view.record_link_origin();
        view.go_to(2);
        view.record_link_landing();
        let pulse = view.link_flash.as_ref().unwrap();
        assert_eq!(pulse.line, 2);
        let started = pulse.started;
        assert!(!view.expire_link_flash(started + Duration::from_millis(8)));
        assert!(view.expire_link_flash(started + Duration::from_millis(16)));
        assert!(view.expire_link_flash(started + Duration::from_millis(800)));
        assert_eq!(view.marks.len(), 2);
        view.handle(key());
        view.wait_for_search_work();
        assert_eq!(view.point, 1);
        view.record_link_origin();
        view.go_to(2);
        view.record_link_landing();
        view.go_to(3);
        view.handle(key());
        view.wait_for_search_work();
        assert_eq!(view.point, 2);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn imenu_accept_and_mouse_selection_push_source_marks() {
        let path = std::env::temp_dir()
            .join(format!("ov-source-mark-input-{}", std::process::id()))
            .with_extension("rs");
        std::fs::write(&path, "// start\nfn target() {}\nfn later() {}\n").unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: Some(1),
            search: None,
            column: None,
        };
        let mut view = SourceView::open(&link, 80, 12).unwrap();
        view.wait_for_outline();
        view.handle(Event::Key(crossterm::event::KeyEvent::new(
            KeyCode::Char('t'),
            KeyModifiers::ALT,
        )));
        view.wait_for_search_work();
        key(&mut view, KeyCode::Down, KeyModifiers::NONE);
        view.handle(Event::Key(crossterm::event::KeyEvent::new(
            KeyCode::Enter,
            KeyModifiers::NONE,
        )));
        view.wait_for_search_work();
        assert_eq!(view.point, 2);
        assert_eq!(view.marks.last().unwrap().line, 1);
        let layout = view.frame_layout();
        let mouse_row = layout.rects.body.y + (2usize.saturating_sub(layout.content_top(view.top)));
        view.handle(Event::Mouse(crossterm::event::MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 1,
            row: mouse_row as u16,
            modifiers: KeyModifiers::NONE,
        }));
        view.wait_for_search_work();
        assert_eq!(view.point, 3);
        assert_eq!(view.marks.last().unwrap().line, 2);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn imenu_mouse_wheel_and_click_select_visible_results() {
        let path = std::env::temp_dir()
            .join(format!("ov-imenu-mouse-{}", std::process::id()))
            .with_extension("rs");
        std::fs::write(&path, "fn first() {}\nfn second() {}\nfn third() {}\n").unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: Some(1),
            search: None,
            column: None,
        };
        let mut view = SourceView::open(&link, 80, 12).unwrap();
        view.wait_for_outline();
        view.handle(Event::Key(crossterm::event::KeyEvent::new(
            KeyCode::Char('t'),
            KeyModifiers::ALT,
        )));
        view.wait_for_search_work();
        assert_eq!(view.picker.as_ref().unwrap().matches.len(), 3);
        let mouse = |kind, row| {
            Event::Mouse(crossterm::event::MouseEvent {
                kind,
                column: 2,
                row,
                modifiers: KeyModifiers::NONE,
            })
        };
        view.handle(mouse(MouseEventKind::ScrollDown, 8));
        view.wait_for_search_work();
        assert_eq!(view.picker.as_ref().unwrap().selected, 1);
        assert_eq!(view.point, 2);
        let first_result = view.frame_layout().frame_panel().candidates.y as u16;
        view.handle(mouse(MouseEventKind::Down(MouseButton::Left), first_result));
        view.wait_for_search_work();
        assert_eq!(view.picker.as_ref().unwrap().selected, 0);
        assert_eq!(view.point, 1);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn source_tree_shows_symbols_and_enter_jumps_with_a_mark() {
        let path = std::env::temp_dir()
            .join(format!("ov-source-tree-{}", std::process::id()))
            .with_extension("rs");
        std::fs::write(
            &path,
            "mod inner {\n    pub fn first() {}\n    pub fn second() {}\n}\n",
        )
        .unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: Some(2),
            search: None,
            column: None,
        };
        let mut view = SourceView::open(&link, 80, 12).unwrap();
        view.wait_for_outline();
        assert!(view.outline_ready);
        let key = |code| Event::Key(crossterm::event::KeyEvent::new(code, KeyModifiers::NONE));
        view.handle(key(KeyCode::Char('t')));
        view.wait_for_search_work();
        if !view.tree_only() {
            view.handle(key(KeyCode::Char('t')));
            view.wait_for_search_work();
        }
        assert!(view.tree_only());
        let mut frame = Canvas::new(200, 60);
        view.draw(&mut frame).unwrap();
        let frame = ov_text::strip_ansi(&frame.ansi());
        assert!(frame.contains("fn first"));
        assert!(frame.contains("fn second"));
        view.handle(Event::Mouse(crossterm::event::MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 0,
            row: 2,
            modifiers: KeyModifiers::NONE,
        }));
        view.wait_for_search_work();
        view.handle(key(KeyCode::Enter));
        view.wait_for_search_work();
        assert!(!view.tree_only());
        assert_eq!(view.point, 3);
        assert_eq!(view.marks.last().unwrap().line, 2);
        view.handle(key(KeyCode::Char('t')));
        view.wait_for_search_work();
        view.handle(key(KeyCode::Esc));
        view.wait_for_search_work();
        assert!(!view.tree_only());
        assert_eq!(view.point, 3);
        view.handle(key(KeyCode::Char('t')));
        view.wait_for_search_work();
        assert!(!view.handle(Event::Key(KeyEvent::new(
            KeyCode::Char('g'),
            KeyModifiers::CONTROL,
        ))));
        assert!(!view.tree_only());
        let enclosing = std::iter::successors(view.header_entry(HeaderAnchor::Point), |entry| {
            view.outline_parent(*entry)
        });
        assert_eq!(enclosing.count(), 2);
        view.handle(Event::Key(crossterm::event::KeyEvent::new(
            KeyCode::Char('t'),
            KeyModifiers::ALT,
        )));
        view.wait_for_search_work();
        for ch in "inner".chars() {
            view.handle(key(KeyCode::Char(ch)));
            view.wait_for_search_work();
        }
        let mut frame = Canvas::new(200, 60);
        view.draw(&mut frame).unwrap();
        assert!(frame.ansi().contains("\x1b[48;2;139;0;0m"));
        view.handle(key(KeyCode::Esc));
        view.wait_for_search_work();
        assert!(!view.handle(Event::Key(KeyEvent::new(
            KeyCode::Char('g'),
            KeyModifiers::CONTROL,
        ))));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn source_isearch_accepts_and_cancels_with_marks() {
        let path = std::env::temp_dir()
            .join(format!("ov-source-search-{}", std::process::id()))
            .with_extension("rs");
        let source = (1..=40)
            .map(|line| format!("let item_{line} = {line};\n"))
            .collect::<String>();
        std::fs::write(&path, source).unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: Some(10),
            search: None,
            column: None,
        };
        let mut view = SourceView::open(&link, 80, 12).unwrap();
        let key = |code, modifiers| Event::Key(crossterm::event::KeyEvent::new(code, modifiers));
        view.handle(key(KeyCode::Char('s'), KeyModifiers::CONTROL));
        view.wait_for_search_work();
        assert_eq!(view.picker_rows(), 4);
        assert!(view.search().unwrap().matches.is_empty());
        for ch in "item_20".chars() {
            view.handle(key(KeyCode::Char(ch), KeyModifiers::NONE));
            view.wait_for_search_work();
        }
        assert_eq!(
            view.picker_rows(),
            4,
            "matches use the shared search height"
        );
        assert_eq!(view.point, 20);
        assert_eq!(view.search().unwrap().matches, vec![20]);
        for _ in "item_20".chars() {
            view.handle(key(KeyCode::Backspace, KeyModifiers::NONE));
            view.wait_for_search_work();
        }
        assert_eq!(view.picker_rows(), 4);
        assert_eq!(
            view.point, 10,
            "clearing isearch restores its starting point"
        );
        for ch in "item_20".chars() {
            view.handle(key(KeyCode::Char(ch), KeyModifiers::NONE));
            view.wait_for_search_work();
        }
        view.handle(key(KeyCode::Enter, KeyModifiers::NONE));
        view.wait_for_search_work();
        assert!(view.search().is_none());
        assert_eq!(view.marks.last().unwrap().line, 10);
        view.handle(key(KeyCode::Char('r'), KeyModifiers::CONTROL));
        view.wait_for_search_work();
        for ch in "item_30".chars() {
            view.handle(key(KeyCode::Char(ch), KeyModifiers::NONE));
            view.wait_for_search_work();
        }
        assert_eq!(view.point, 30);
        view.handle(key(KeyCode::Char('g'), KeyModifiers::CONTROL));
        view.wait_for_search_work();
        assert!(view.search().is_none());
        assert_eq!(view.point, 20);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn source_isearch_line_faces_keep_origin_through_repeat_wrap_resize_and_direction() {
        let text = format!("// Heading\n// needle BEFORE\n// gap\n// needle ORIGIN {} needle\n// gap\n// needle AFTER\n", "padding ".repeat(7));
        let text = text.as_str();
        for width in [100, 54] {
            for reverse in [false, true] {
                let link = FileLink {
                    path: "origin.rs".into(),
                    revision: None,
                    line: Some(4),
                    search: None,
                    column: None,
                };
                let resource = crate::resource::ResourceData::new(text.as_bytes().to_vec(), None);
                let mut view = SourceView::from_resource(
                    &link,
                    &crate::mode::FUNDAMENTAL_MODE,
                    width,
                    30,
                    None,
                    resource,
                )
                .unwrap();
                let mut mark = view.current_mark();
                mark.exact = crate::position::LiteralPosition::new(
                    &view.resource,
                    text.find("ORIGIN").unwrap(),
                    crate::document::Affinity::After,
                );
                mark.column = 11;
                view.restore_mark(mark);
                assert_eq!(
                    view.source_point().unwrap().byte(),
                    text.find("ORIGIN").unwrap()
                );
                view.start_search(reverse);
                view.search_mut().unwrap().query = "needle".into();
                view.refresh_search();
                view.wait_for_search_work();
                let original = view.search().unwrap().origin.clone();
                let check = |view: &mut SourceView, reverse: bool| {
                    let mut canvas = Canvas::new(view.width, view.height);
                    view.draw(&mut canvas).unwrap();
                    let rect = view.frame_layout().panel.candidates;
                    let expected = if view.search().unwrap().query == "needle ORIGIN" {
                        vec![(4, false), (4, false), (4, false)]
                    } else {
                        vec![(2, !reverse), (4, false), (4, false), (6, reverse)]
                    };
                    assert_eq!(
                        super::super::search_ui::result_line_faces(
                            &canvas,
                            rect.y..rect.y + rect.height
                        ),
                        expected
                    );
                    assert_eq!(view.search().unwrap().origin, original);
                };
                for _ in 0..9 {
                    check(&mut view, reverse);
                    view.handle(Event::Key(KeyEvent::new(
                        KeyCode::Char(if reverse { 'r' } else { 's' }),
                        KeyModifiers::CONTROL,
                    )));
                    view.wait_for_search_work();
                }
                view.search_mut().unwrap().query = "needle ORIGIN".into();
                view.refresh_search();
                view.wait_for_search_work();
                check(&mut view, reverse);
                view.search_mut().unwrap().query = "needle".into();
                view.refresh_search();
                view.wait_for_search_work();
                let old_rows = view.visible.len;
                view.resize(if width == 100 { 54 } else { 100 }, 30);
                assert_ne!(view.visible.len, old_rows, "resize changes wrapped rows");
                check(&mut view, reverse);
                view.handle(Event::Key(KeyEvent::new(
                    KeyCode::Char(if reverse { 's' } else { 'r' }),
                    KeyModifiers::CONTROL,
                )));
                view.wait_for_search_work();
                check(&mut view, !reverse);
                view.handle(Event::Key(KeyEvent::new(
                    KeyCode::Char('g'),
                    KeyModifiers::CONTROL,
                )));
                view.wait_for_search_work();
                assert!(view.search().is_none());
                assert_eq!(view.point, 4);
                view.land_on_link(6, None, None);
                view.start_search(false);
                view.search_mut().unwrap().query = "needle".into();
                view.refresh_search();
                view.wait_for_search_work();
                let mut canvas = Canvas::new(view.width, view.height);
                view.draw(&mut canvas).unwrap();
                let rect = view.frame_layout().panel.candidates;
                assert_eq!(
                    super::super::search_ui::result_line_faces(
                        &canvas,
                        rect.y..rect.y + rect.height
                    ),
                    vec![(2, true), (4, true), (4, true), (6, false)]
                );
            }
        }
    }

    #[test]
    fn source_search_reaches_wrapped_results_and_preserves_selection_on_reverse() {
        let path = std::env::temp_dir()
            .join(format!("ov-source-search-order-{}", std::process::id()))
            .with_extension("rs");
        std::fs::write(
            &path,
            "// root\n// needle one\n// needle two\n// needle three\n// needle four\n",
        )
        .unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: Some(3),
            search: None,
            column: None,
        };
        let mut view = SourceView::open(&link, 80, 24).unwrap();
        view.start_search(false);
        view.search_mut().unwrap().query = "needle".to_owned();
        view.refresh_search();
        view.wait_for_search_work();
        assert_eq!(view.search().unwrap().matches, [2, 3, 4, 5]);
        for _ in 0..3 {
            view.step_search(1, false);
            view.wait_for_search_work();
        }
        assert_eq!(view.point, 2);
        assert_eq!(view.search().unwrap().matches, [2, 3, 4, 5]);
        view.step_search(1, false);
        view.wait_for_search_work();
        assert_eq!(view.point, 3);
        view.switch_search_direction(true);
        view.wait_for_search_work();
        assert_eq!(view.search().unwrap().matches, [2, 3, 4, 5]);
        assert_eq!(view.point, 3);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn source_search_lists_lines_matching_every_component_in_any_order() {
        let path = std::env::temp_dir()
            .join(format!("ov-source-search-orderless-{}", std::process::id()))
            .with_extension("rs");
        std::fs::write(
            &path,
            "// root\n// needle one\n// needle two\n// two needles\n",
        )
        .unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: Some(1),
            search: None,
            column: None,
        };
        let mut view = SourceView::open(&link, 80, 24).unwrap();
        view.start_search(false);
        let mut matched = |query: &str| {
            view.search_mut().unwrap().query = query.to_owned();
            view.refresh_search();
            view.wait_for_search_work();
            let mut lines = view.search().unwrap().matches.clone();
            lines.sort_unstable();
            lines
        };
        assert_eq!(matched("needle"), [2, 3, 4]);
        assert_eq!(matched("two needle"), [3, 4]);
        assert_eq!(matched("needle two"), [3, 4]);
        assert_eq!(matched("!two needle"), [2]);
        assert_eq!(matched("^// r"), [1]);
        assert_eq!(matched(",nt"), [3]);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn same_line_search_selection_requests_newly_exposed_candidate_chunks() {
        use super::super::buffer::StyledRows;

        let source = format!(
            "// {}\n{}// needle\n",
            "needle ".repeat(30),
            "// filler\n".repeat(600)
        );
        for width in [100, 54] {
            let (mut view, path) = open_ready(
                &format!("search-candidate-demand-{width}"),
                "rs",
                &source,
                None,
            );
            view.resize(width, 24);
            view.wait_until("initial full cache", |view| view.fully_cached);
            view.suspend_highlighting();
            view.resume_highlighting();
            assert_eq!(view.worker_setup.demand, HighlightDemand::Nearby);
            view.start_search(false);
            view.search_mut().unwrap().query = "needle".to_owned();
            view.refresh_search();
            view.wait_for_search_work();
            view.wait_until("settled initial search demand", |view| {
                view.pending.is_empty() && view.first_viewport_ready()
            });
            let chunk = (602 - 1) / CHUNK;
            assert!(!view.row_exact(602));
            assert!(!view.pending.contains(&chunk));
            assert!(!view.visible_mark_chunks().contains(&chunk));
            let top = view.top;
            for _ in 0..29 {
                view.step_search(1, true);
                view.wait_for_search_work();
                assert_eq!(view.point, 1, "selection stays among first-line matches");
                assert_eq!(view.top, top, "contents viewport does not move");
                if view.visible_mark_chunks().contains(&chunk) {
                    view.visible_rows_styled();
                    assert!(
                        view.row_exact(602) || view.pending.contains(&chunk),
                        "newly exposed candidate line 602 needs exact or pending syntax"
                    );
                    break;
                }
            }
            assert!(view.visible_mark_chunks().contains(&chunk));
            std::fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn source_isearch_steps_between_same_line_occurrences_in_both_directions() {
        let path = std::env::temp_dir()
            .join(format!(
                "ov-source-search-occurrences-{}",
                std::process::id()
            ))
            .with_extension("rs");
        let text = "// needle needle needle\n";
        std::fs::write(&path, text).unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: Some(1),
            search: None,
            column: None,
        };
        let mut view = SourceView::open(&link, 80, 24).unwrap();
        view.start_search(false);
        view.search_mut().unwrap().query = "needle".to_owned();
        view.refresh_search();
        view.wait_for_search_work();
        assert_eq!(view.search().unwrap().matches, [1]);
        assert_eq!(view.search().unwrap().occurrences.occurrences.len(), 3);
        let ends = [
            text.find("needle").unwrap() + 6,
            text.match_indices("needle").nth(1).unwrap().0 + 6,
            text.rfind("needle").unwrap() + 6,
        ];
        assert_eq!(view.source_point().unwrap().byte(), ends[0]);
        view.step_search(1, true);
        view.wait_for_search_work();
        assert_eq!(view.source_point().unwrap().byte(), ends[1]);
        view.step_search(1, true);
        view.wait_for_search_work();
        assert_eq!(view.source_point().unwrap().byte(), ends[2]);
        view.step_search(1, true);
        view.wait_for_search_work();
        assert_eq!(view.source_point().unwrap().byte(), ends[0]);
        view.switch_search_direction(true);
        view.wait_for_search_work();
        assert_eq!(
            view.search().unwrap().occurrences.selected().unwrap().start,
            3
        );
        view.step_search(-1, true);
        view.wait_for_search_work();
        assert_eq!(
            view.search().unwrap().occurrences.selected().unwrap().start,
            17
        );
        assert_eq!(
            view.source_point().unwrap().byte(),
            text.rfind("needle").unwrap()
        );
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn clipped_source_search_keeps_tab_display_offsets_stable_after_anchor_proof() {
        let path = std::env::temp_dir()
            .join(format!("ov-source-search-tab-{}", std::process::id()))
            .with_extension("rs");
        let text = "// \tneedle needle\n";
        std::fs::write(&path, text).unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: Some(1),
            search: None,
            column: None,
        };
        let mut view = SourceView::open(&link, 30, 24).unwrap();
        view.start_search(false);
        view.search_mut().unwrap().query = "needle".to_owned();
        view.refresh_search();
        view.wait_for_search_work();
        let first = view.search().unwrap().occurrences.occurrences.clone();
        assert_eq!(first.len(), 2);
        assert_eq!(
            first
                .iter()
                .map(|occurrence| occurrence.start)
                .collect::<Vec<_>>(),
            [8, 15]
        );
        view.refresh_search();
        view.wait_for_search_work();
        let refreshed = view.search().unwrap().occurrences.occurrences.clone();
        assert_eq!(refreshed, first);
        view.step_search(1, true);
        view.wait_for_search_work();
        assert_eq!(
            view.source_point().unwrap().byte(),
            text.rfind("needle").unwrap() + 6
        );
        let mut frame = Canvas::new(30, 24);
        view.draw(&mut frame).unwrap();
        let body_row = (0..frame.height())
            .find(|&row| {
                let text = frame.row_text(row);
                text.starts_with("//") && text.matches("needle").count() == 2
            })
            .unwrap();
        let body = frame.row_text(body_row);
        let body_matches: Vec<_> = body.match_indices("needle").map(|(at, _)| at).collect();
        assert_eq!(body_matches.len(), 2);
        assert_eq!(
            frame
                .palette
                .rgb_of(frame.row(body_row)[body_matches[0]].fg),
            faces::SEARCH_MATCH.get().fg
        );
        assert_eq!(
            frame
                .palette
                .rgb_of(frame.row(body_row)[body_matches[1]].fg),
            faces::SEARCH_CURRENT_MATCH.get().fg
        );
        let candidate_row = (0..frame.height())
            .find(|&row| {
                let text = frame.row_text(row);
                text.contains('»') && text.contains("needle")
            })
            .unwrap();
        let candidate = frame.row_text(candidate_row);
        let candidate_matches: Vec<_> = candidate
            .match_indices("needle")
            .map(|(at, _)| at)
            .collect();
        assert_eq!(candidate_matches.len(), 2);
        assert_eq!(
            frame
                .palette
                .rgb_of(frame.row(candidate_row)[candidate_matches[0]].fg),
            faces::SEARCH_MATCH.get().fg
        );
        assert_eq!(
            frame
                .palette
                .rgb_of(frame.row(candidate_row)[candidate_matches[1]].fg),
            faces::SEARCH_CURRENT_MATCH.get().fg
        );
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..32 {
                view.step_search(1, true);
                view.wait_for_search_work();
                view.step_search(-1, true);
                view.wait_for_search_work();
            }
        });
        assert_eq!(allocations, 0);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn clipped_source_same_line_search_steps_scale_without_allocations() {
        let source = format!("fn repeated() {{\n // {}\n}}\n", "needle ".repeat(100_000));
        let (mut view, path) = open_ready("same-line-isearch", "rs", &source, None);
        view.buffer.line_wrap.toggle();
        super::super::line_wrap::LineWrapOwner::reconcile_line_wrap(&mut view);
        view.wait_for_first_viewport(&WorkerPermit::for_test())
            .unwrap();
        assert!(!view.projection_wrapped);
        assert!(!view.literal_lines.is_empty());
        view.start_search(false);
        view.search_mut().unwrap().query = "needle".to_owned();
        view.refresh_search();
        view.wait_for_search_work();
        assert_eq!(
            view.search().unwrap().occurrences.occurrences.len(),
            100_000
        );
        assert_eq!(view.search_identity_fact(2), Some(true));
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..64 {
                view.step_search(1, true);
                view.wait_for_search_work();
                view.step_search(-1, true);
                view.wait_for_search_work();
            }
        });
        assert_eq!(allocations, 0);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn clipped_source_result_draw_allocations_do_not_scale_with_occurrences() {
        let draw_allocations = |count, width| {
            let source = format!("fn repeated() {{\n // {}\n}}\n", "needle ".repeat(count));
            let name = format!("isearch-draw-{count}-{width}");
            let (mut view, path) = open_ready(&name, "rs", &source, None);
            view.resize(width, 24);
            view.buffer.line_wrap.toggle();
            super::super::line_wrap::LineWrapOwner::reconcile_line_wrap(&mut view);
            view.wait_for_first_viewport(&WorkerPermit::for_test())
                .unwrap();
            assert!(!view.projection_wrapped);
            assert!(!view.literal_lines.is_empty());
            view.start_search(false);
            view.search_mut().unwrap().query = "needle".to_owned();
            view.refresh_search();
            view.wait_for_search_work();
            assert_eq!(view.search().unwrap().occurrences.occurrences.len(), count);
            assert_eq!(view.search_identity_fact(2), Some(true));
            let mut frame = Canvas::new(width, 24);
            view.draw(&mut frame).unwrap();
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                for _ in 0..20 {
                    view.draw(&mut frame).unwrap();
                }
            });
            std::fs::remove_file(path).unwrap();
            allocations
        };
        for width in [100, 54] {
            let allocations_100k = draw_allocations(100_000, width);
            let allocations_200k = draw_allocations(200_000, width);
            assert_eq!(allocations_100k, allocations_200k);
            assert!(
                allocations_100k <= 780,
                "{allocations_100k} allocations at width {width}"
            );
        }
    }

    #[test]
    fn c307_sanitized_literal_point_uses_raw_wrap_map_after_resize() {
        use super::super::motion::CursorWindow;
        let raw = format!(
            "{}\u{85}界 selected {}\n",
            "a".repeat(48),
            "tail ".repeat(30)
        );
        let link = FileLink {
            path: PathBuf::from("raw.txt"),
            revision: None,
            line: None,
            search: None,
            column: None,
        };
        let resource = crate::resource::ResourceData::new(raw.as_bytes().to_vec(), None);
        let mut view = SourceView::from_resource(
            &link,
            &crate::mode::FUNDAMENTAL_MODE,
            100,
            30,
            None,
            resource.clone(),
        )
        .unwrap();
        let byte = raw.find("selected").unwrap();
        view.put_character_point(byte);
        let saved = view.current_mark();
        for width in [54, 100, 54] {
            view.resize(width, 30);
            assert_eq!(view.current_mark().exact, saved.exact);
            let part = view.literal_lines[0]
                .row_for_raw_byte(byte, crate::document::Affinity::Before)
                .unwrap();
            assert_eq!(view.point_part, Some((1, part)));
            assert_eq!(view.row_for_source_mark(saved.clone()), Some(part));
        }
        let state = reload::State::capture(&mut view);
        view.point_position = crate::position::LiteralPosition::new(
            &resource,
            byte,
            crate::document::Affinity::After,
        );
        assert!(!state.still_current(&mut view, false));
    }

    #[test]
    fn c307_source_terminator_commands_present_exact_points() {
        use super::super::{
            buffer_store::{BufferStore, Provisional},
            motion::CursorWindow,
            presenter::ScreenPresenter,
        };
        for mode in [&crate::mode::RUST_MODE, &crate::mode::FUNDAMENTAL_MODE] {
            for width in [100, 54, 12] {
                for (raw, end_column) in [
                    ("λ\r\n", 1),
                    ("x\n", 1),
                    ("\n", 0),
                    ("\r\n", 0),
                    ("λe\u{301}界\n", 4),
                    ("λ界", 3),
                    ("\t界\n", 10),
                ] {
                    let link = FileLink {
                        path: PathBuf::from("terminators.rs"),
                        revision: None,
                        line: None,
                        search: None,
                        column: None,
                    };
                    let resource =
                        crate::resource::ResourceData::new(raw.as_bytes().to_vec(), None);
                    let mut view =
                        SourceView::from_resource(&link, mode, width, 30, None, resource.clone())
                            .unwrap();
                    view.wait_for_first_viewport(&WorkerPermit::for_test())
                        .unwrap();
                    let mut store = BufferStore::default();
                    let registered = store
                        .register(
                            Provisional {
                                key: (link.path.clone(), None).into(),
                                payload: (),
                            },
                            mode,
                        )
                        .unwrap();
                    let runtime = registered.lease.runtime();
                    store.admit_resource(runtime, resource.clone()).unwrap();
                    store.activate(runtime).unwrap();
                    let mut canvas = Canvas::new(width, 30);
                    let mut presenter = ScreenPresenter::default();
                    let mut output = Vec::new();
                    let paint = |view: &mut SourceView,
                                 canvas: &mut Canvas,
                                 presenter: &mut ScreenPresenter,
                                 output: &mut Vec<u8>| {
                        canvas.begin_frame(width, 30);
                        canvas.positions.buffer = Some(runtime.buffer);
                        view.draw(canvas).unwrap();
                        output.clear();
                        presenter.present(output, canvas).unwrap();
                    };
                    view.move_line_boundary(true);
                    let line_end = raw.find('\n').unwrap_or(raw.len());
                    assert_eq!(view.source_point().unwrap().byte(), line_end);
                    paint(&mut view, &mut canvas, &mut presenter, &mut output);
                    let layout = view.frame_layout();
                    assert_eq!(
                        canvas.cursor(),
                        Some((layout.rects.body.x + end_column, layout.rects.body.y,)),
                        "mode {} width {width} raw {raw:?}",
                        mode.label,
                    );
                    // Scalar motion visits CR, LF and trailing-newline EOF
                    // without changing their raw position or saved affinity.
                    view.put_character_point(0);
                    for byte in raw.char_indices().map(|(byte, _)| byte).chain([raw.len()]) {
                        assert_eq!(view.source_point().unwrap().byte(), byte);
                        for affinity in [
                            crate::document::Affinity::Before,
                            crate::document::Affinity::After,
                        ] {
                            view.point_position =
                                crate::position::LiteralPosition::new(&resource, byte, affinity);
                            view.sync_point_part();
                            let mark = view.current_mark();
                            paint(&mut view, &mut canvas, &mut presenter, &mut output);
                            // Expanded tabs retain the shared replacement
                            // endpoint policy: their start proves Before.
                            // Terminator boundaries prove either affinity.
                            let replacement_start = view.projection_wrapped
                                && raw.as_bytes().get(byte) == Some(&b'\t')
                                && affinity == crate::document::Affinity::After;
                            assert_eq!(
                                canvas.cursor().is_some(),
                                !replacement_start,
                                "{raw:?}: {byte} {affinity:?}",
                            );
                            assert_eq!(view.current_mark().exact, mark.exact);
                        }
                        view.move_character(true);
                    }
                    // Enter the actual warmed source command and presentation
                    // paths, including the terminator proof on every frame.
                    for _ in 0..3 {
                        view.put_character_point(0);
                        view.move_line_boundary(true);
                        paint(&mut view, &mut canvas, &mut presenter, &mut output);
                    }
                    let (_, allocations) = crate::alloc_count::count_allocations(|| {
                        for _ in 0..4 {
                            view.put_character_point(0);
                            view.move_line_boundary(true);
                            view.move_character(true);
                            view.move_character(false);
                            view.move_line_boundary(false);
                            paint(&mut view, &mut canvas, &mut presenter, &mut output);
                        }
                    });
                    assert_eq!(allocations, 0, "{raw:?}, width {width}");
                }
            }
        }
    }

    #[test]
    fn c307_source_terminators_follow_final_wrap_and_reject_clipping() {
        use super::super::{
            buffer_store::{BufferStore, Provisional},
            motion::CursorWindow,
            presenter::ScreenPresenter,
        };
        for mode in [&crate::mode::RUST_MODE, &crate::mode::FUNDAMENTAL_MODE] {
            for width in [100, 54, 12] {
                let raw = format!("\t界{}end\r\n", "x".repeat(width * 2));
                let link = FileLink {
                    path: PathBuf::from("wrapped-terminators.rs"),
                    revision: None,
                    line: None,
                    search: None,
                    column: None,
                };
                let resource = crate::resource::ResourceData::new(raw.as_bytes().to_vec(), None);
                let mut view =
                    SourceView::from_resource(&link, mode, width, 30, None, resource.clone())
                        .unwrap();
                view.wait_for_first_viewport(&WorkerPermit::for_test())
                    .unwrap();
                let mut store = BufferStore::default();
                let registered = store
                    .register(
                        Provisional {
                            key: (link.path.clone(), None).into(),
                            payload: (),
                        },
                        mode,
                    )
                    .unwrap();
                let runtime = registered.lease.runtime();
                store.admit_resource(runtime, resource.clone()).unwrap();
                store.activate(runtime).unwrap();
                let mut canvas = Canvas::new(width, 30);
                let mut presenter = ScreenPresenter::default();
                view.move_line_boundary(true);
                let lf = raw.len() - 1;
                assert_eq!(view.source_point().unwrap().byte(), lf);
                for byte in [lf - 1, lf, raw.len()] {
                    view.put_character_point(byte);
                    canvas.begin_frame(width, 30);
                    canvas.positions.buffer = Some(runtime.buffer);
                    view.draw(&mut canvas).unwrap();
                    presenter
                        .present(&mut std::io::sink(), &mut canvas)
                        .unwrap();
                    if let Some(literal) = view.literal_lines.first() {
                        let part = literal.rows.len() - 1;
                        assert_eq!(view.point_part, Some((1, part)));
                        let last = &literal.rows[part];
                        let layout = view.frame_layout();
                        assert_eq!(
                            canvas.cursor(),
                            Some((
                                layout.rects.body.x + last.indent + last.columns.end
                                    - last.columns.start,
                                layout.rects.body.y + part - view.top,
                            )),
                            "wrapped {width}: {byte}",
                        );
                    } else {
                        assert_eq!(canvas.cursor(), None, "clipped {width}: {byte}");
                        assert!(canvas
                            .positions
                            .scratch
                            .iter()
                            .all(|run| run.kind != crate::render::provenance::Kind::Hidden));
                    }
                }
                // A bare CR is a sanitized source character. It cannot be
                // treated as omitted CRLF syntax at the body boundary.
                let raw = "x\r";
                let resource = crate::resource::ResourceData::new(raw.as_bytes().to_vec(), None);
                let mut bare =
                    SourceView::from_resource(&link, mode, width, 30, None, resource).unwrap();
                bare.wait_for_first_viewport(&WorkerPermit::for_test())
                    .unwrap();
                bare.move_line_boundary(true);
                assert_eq!(bare.source_point().unwrap().byte(), raw.len());
                canvas.begin_frame(width, 30);
                canvas.positions.buffer = Some(runtime.buffer);
                bare.draw(&mut canvas).unwrap();
                assert!(canvas
                    .positions
                    .scratch
                    .iter()
                    .all(|run| run.kind != crate::render::provenance::Kind::Hidden));
            }
        }
    }

    #[test]
    fn c307_source_newline_motion_keeps_blank_cursor_proved() {
        use super::super::{
            buffer_store::{BufferStore, Provisional},
            motion::CursorWindow,
            presenter::ScreenPresenter,
        };
        for mode in [&crate::mode::RUST_MODE, &crate::mode::FUNDAMENTAL_MODE] {
            for width in [100, 54, 12] {
                let link = FileLink {
                    path: PathBuf::from("boundaries.rs"),
                    revision: None,
                    line: None,
                    search: None,
                    column: None,
                };
                let raw = "λ\r\n\r\n\t界\nlast";
                let resource = crate::resource::ResourceData::new(raw.as_bytes().to_vec(), None);
                let mut view =
                    SourceView::from_resource(&link, mode, width, 30, None, resource.clone())
                        .unwrap();
                view.wait_for_first_viewport(&WorkerPermit::for_test())
                    .unwrap();
                let mut store = BufferStore::default();
                let registered = store
                    .register(
                        Provisional {
                            key: (link.path.clone(), None).into(),
                            payload: (),
                        },
                        mode,
                    )
                    .unwrap();
                let runtime = registered.lease.runtime();
                store.admit_resource(runtime, resource.clone()).unwrap();
                store.activate(runtime).unwrap();
                let mut canvas = Canvas::new(width, 30);
                let mut presenter = ScreenPresenter::default();
                let paint = |view: &mut SourceView,
                             canvas: &mut Canvas,
                             presenter: &mut ScreenPresenter| {
                    canvas.begin_frame(width, 30);
                    canvas.positions.buffer = Some(runtime.buffer);
                    view.draw(canvas).unwrap();
                    presenter.present(&mut std::io::sink(), canvas).unwrap();
                };
                // Raw CRLF is crossed one scalar at a time; both physical blank
                // line boundaries and ordinary glyphs keep native authority.
                for byte in [0, 2, 3, 4, 5, 6, 7, 10] {
                    super::super::motion::CursorWindow::put_character_point(&mut view, byte);
                    assert_eq!(view.current_mark().exact.as_ref().unwrap().byte(), byte);
                    paint(&mut view, &mut canvas, &mut presenter);
                    if byte == 4 || byte == 6 {
                        assert!(
                            canvas.cursor().is_some(),
                            "blank/source start: {width} {byte}"
                        );
                    }
                }
                view.put_character_point(2);
                view.move_character(true);
                view.move_character(true);
                assert_eq!(view.current_mark().exact.unwrap().byte(), 4);
                paint(&mut view, &mut canvas, &mut presenter);
                assert!(canvas.cursor().is_some());
                view.move_character(false);
                view.move_character(false);
                assert_eq!(view.current_mark().exact.unwrap().byte(), 2);
                for _ in 0..3 {
                    paint(&mut view, &mut canvas, &mut presenter);
                }
                let (_, allocations) = crate::alloc_count::count_allocations(|| {
                    view.move_character(true);
                    view.move_character(false);
                });
                assert_eq!(allocations, 0);
            }
        }
    }

    #[test]
    fn c307_literal_point_crosses_newlines_and_retains_mark_affinity() {
        use super::super::motion::CursorWindow;
        let link = FileLink {
            path: PathBuf::from("literal.rs"),
            revision: None,
            line: None,
            search: None,
            column: None,
        };
        let resource = crate::resource::ResourceData::new("λ\n\n界\n".as_bytes().to_vec(), None);
        let mut view = SourceView::from_resource(
            &link,
            &crate::mode::RUST_MODE,
            54,
            30,
            None,
            resource.clone(),
        )
        .unwrap();
        view.move_character(true);
        assert_eq!(
            (
                view.point,
                view.editor_column(),
                view.current_mark().exact.unwrap().byte()
            ),
            (1, 2, "λ".len())
        );
        view.move_character(true);
        assert_eq!(
            (
                view.point,
                view.editor_column(),
                view.current_mark().exact.unwrap().byte()
            ),
            (2, 1, "λ\n".len())
        );
        view.move_character(true);
        assert_eq!(view.point, 3);
        view.move_character(false);
        assert_eq!((view.point, view.editor_column()), (2, 1));
        let saved = view.current_mark();
        view.move_character(false);
        view.restore_mark(saved.clone());
        assert_eq!(view.current_mark().exact, saved.exact);
        let document: super::super::Mark = saved.clone().into();
        super::super::window::CompanionView::push_origin(&mut view, document);
        assert_eq!(view.buffer.marks.last().unwrap().exact, saved.exact);
    }

    #[test]
    fn arrow_keys_move_point_after_isearch_when_file_fits_viewport() {
        let path = std::env::temp_dir()
            .join(format!("ov-source-short-search-{}", std::process::id()))
            .with_extension("rs");
        std::fs::write(&path, "fn first() {}\nfn target() {}\nfn last() {}\n").unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: None,
            search: None,
            column: None,
        };
        let mut view = SourceView::open(&link, 80, 24).unwrap();
        let key = |code| Event::Key(KeyEvent::new(code, KeyModifiers::NONE));
        view.handle(key(KeyCode::Down));
        view.wait_for_search_work();
        assert_eq!(view.point, 2);
        view.handle(key(KeyCode::Up));
        view.wait_for_search_work();
        assert_eq!(view.point, 1);
        view.handle(Event::Key(KeyEvent::new(
            KeyCode::Char('s'),
            KeyModifiers::CONTROL,
        )));
        view.wait_for_search_work();
        for ch in "target".chars() {
            view.handle(key(KeyCode::Char(ch)));
            view.wait_for_search_work();
        }
        assert_eq!(view.point, 2);
        view.handle(key(KeyCode::Enter));
        view.wait_for_search_work();
        assert!(view.search().is_none());
        view.handle(key(KeyCode::Down));
        view.wait_for_search_work();
        assert_eq!(view.point, 3);
        view.handle(key(KeyCode::Up));
        view.wait_for_search_work();
        assert_eq!(view.point, 2);
        std::fs::remove_file(path).unwrap();
    }

    fn numbered_source_view(name: &str, lines: usize) -> (PathBuf, SourceView) {
        let path = std::env::temp_dir()
            .join(format!("ov-source-{name}-{}", std::process::id()))
            .with_extension("rs");
        let contents: String = (1..=lines).map(|i| format!("// line {i}\n")).collect();
        std::fs::write(&path, contents).unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: None,
            search: None,
            column: None,
        };
        let mut view = SourceView::open(&link, 80, 24).unwrap();
        view.wait_for_outline();
        (path, view)
    }

    #[test]
    fn named_shared_insertion_edits_source_search_with_unicode_and_shift() {
        let link = FileLink {
            path: "query.rs".into(),
            revision: None,
            line: None,
            search: None,
            column: None,
        };
        let resource = crate::resource::ResourceData::new("// é界A!\n".as_bytes().to_vec(), None);
        let mut view =
            SourceView::from_resource(&link, &crate::mode::RUST_MODE, 80, 24, None, resource)
                .unwrap();
        view.start_search(false);
        let mut map = Keymap::document_defaults();
        map.set_modes(
            &crate::mode::RUST_MODE,
            &[Mode::Minibuffer, Mode::Isearch],
            &[],
        );
        for (ch, modifiers) in [
            ('é', KeyModifiers::NONE),
            ('界', KeyModifiers::NONE),
            ('a', KeyModifiers::SHIFT),
            ('1', KeyModifiers::SHIFT),
        ] {
            let key = KeyEvent::new(KeyCode::Char(ch), modifiers);
            let Resolution::Command(command) = map.feed(key) else {
                panic!("insertion must be named");
            };
            assert!(view.search_input_command(Some(command), Some(key), None));
        }
        view.wait_for_search_work();
        assert_eq!(view.search().unwrap().query, "é界A!");
        assert_eq!(view.search().unwrap().input_cursor, "é界A!".len());
        assert!(view.search_input_command(Some(Command::InputSelfInsert), None, None));
        assert_eq!(view.search().unwrap().query, "é界A!");

        let resource = crate::resource::ResourceData::new(b"// alpha\n// alphaz\n".to_vec(), None);
        let mut pasted =
            SourceView::from_resource(&link, &crate::mode::RUST_MODE, 80, 24, None, resource)
                .unwrap();
        pasted.start_search(false);
        let Resolution::Command(command) = map.feed_paste() else {
            panic!("isearch paste must use the named insertion command");
        };
        let paste = Event::Paste("alpha\n".to_owned());
        assert!(super::super::dispatch_paste_if_unowned(
            &paste,
            true,
            |text| {
                assert!(pasted.search_input_command(Some(command), None, Some(text)));
            }
        ));
        let z = KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE);
        let Resolution::Command(command) = map.feed(z) else {
            panic!("typed input must use the named insertion command");
        };
        assert!(pasted.search_input_command(Some(command), Some(z), None));
        pasted.wait_for_search_work();
        assert_eq!(pasted.search().unwrap().query, "alphaz");
        assert!(!pasted.search().unwrap().occurrences.occurrences.is_empty());
    }

    #[test]
    fn boundary_palette_commands_use_source_marks_with_rebound_keys() {
        use super::super::command_palette::{Action, CommandPalette};
        use super::super::keymap::{Command, CommandContext, Keymap};
        for width in [100, 54] {
            let (path, source) = numbered_source_view(&format!("boundary-palette-{width}"), 80);
            let mut view = Some(source);
            view.as_mut().unwrap().resize(width, 30);
            let mut app = super::super::App::new("* Host\n", Path::new("host.org"), width, 30);
            let mut map = Keymap::document_defaults();
            map.bind_kbd("g s", Command::Help).unwrap();
            map.bind_kbd("g e", Command::Help).unwrap();
            map.bind_kbd("C-x s", Command::Start).unwrap();
            map.bind_kbd("C-x e", Command::End).unwrap();
            let context = CommandContext::for_mode(view.as_ref().unwrap().buffer.major_mode);
            let layout = super::super::window::FrameLayout::single(
                super::super::ScreenSize { width, height: 30 },
                super::super::window::PanelRequest {
                    active: true,
                    rows: 12,
                },
                1,
            );
            for (name, command, expected) in [
                ("end-of-buffer", Command::End, 80),
                ("beginning-of-buffer", Command::Start, 1),
            ] {
                let origin = view.as_ref().unwrap().current_mark();
                let mut palette = CommandPalette::for_context(&map, &context);
                for ch in name.chars() {
                    palette.handle(
                        Event::Key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE)),
                        &mut app,
                        &mut view,
                        30,
                        layout,
                    );
                }
                assert_eq!(palette.selected_command(), Some(command));
                assert_eq!(
                    palette.handle(
                        Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
                        &mut app,
                        &mut view,
                        30,
                        layout
                    ),
                    Action::Cancel
                );
                assert_eq!(view.as_ref().unwrap().point, origin.line);
                assert!(view.as_ref().unwrap().marks.is_empty());
                let mut palette = CommandPalette::for_context(&map, &context);
                for ch in name.chars() {
                    palette.handle(
                        Event::Key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE)),
                        &mut app,
                        &mut view,
                        30,
                        layout,
                    );
                }
                assert_eq!(
                    palette.handle(
                        Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
                        &mut app,
                        &mut view,
                        30,
                        layout
                    ),
                    Action::Run(command)
                );
                assert!(palette.accepts(command, &context));
                let source = view.as_mut().unwrap();
                assert!(source.named_input_command(command));
                assert_eq!(source.point, expected);
                assert_eq!(source.marks.last().unwrap().line, origin.line);
                assert!(source.named_input_command(Command::PopMark));
                assert_eq!(source.point, origin.line);
                assert_eq!(source.editor_column(), origin.column);
                // Begin the second command at the opposite boundary.
                source.named_input_command(command);
                source.marks.clear();
            }
            std::fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn named_source_motion_and_search_match_the_raw_key_adapters() {
        let (named_path, mut named) = numbered_source_view("named-commands", 80);
        let (raw_path, mut raw) = numbered_source_view("raw-commands", 80);
        let down = Event::Key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        assert!(named.named_input_command(super::super::keymap::Command::LineDown));
        raw.handle(down);
        raw.wait_for_search_work();
        assert_eq!((named.point, named.top), (raw.point, raw.top));

        let space = Event::Key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
        assert!(named.named_input_command(super::super::keymap::Command::PageDown));
        raw.handle(space);
        raw.wait_for_search_work();
        assert_eq!((named.point, named.top), (raw.point, raw.top));

        let control_s = Event::Key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
        assert!(named.named_input_command(super::super::keymap::Command::IsearchForward));
        raw.handle(control_s);
        raw.wait_for_search_work();
        assert_eq!(named.search().is_some(), raw.search().is_some());
        assert_eq!(named.point, raw.point);
        std::fs::remove_file(named_path).unwrap();
        std::fs::remove_file(raw_path).unwrap();
    }

    #[test]
    fn named_source_motion_restarts_the_recenter_cycle() {
        let (path, mut view) = numbered_source_view("named-recenter", 80);
        let control_l = Event::Key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL));
        view.go_to(40);
        view.named_input_command(super::super::keymap::Command::Recenter);
        assert_ne!(view.recenter, RecenterCycle::default());
        view.named_input_command(super::super::keymap::Command::LineDown);
        assert_eq!(view.recenter, RecenterCycle::default());
        let after_motion = view.point;
        view.named_input_command(super::super::keymap::Command::Recenter);
        let named_top = view.top;
        view.recenter.reset();
        view.go_to(after_motion);
        view.handle(control_l);
        view.wait_for_search_work();
        assert_eq!(view.top, named_top);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn arrow_keys_move_point_within_the_viewport_and_scroll_at_the_edges() {
        let (path, mut view) = numbered_source_view("point-edges", 200);
        let key = |code| Event::Key(KeyEvent::new(code, KeyModifiers::NONE));
        let rows = view.viewport();
        assert!(rows > 5);
        // Down walks point down the rows while the view stays put.
        for press in 1..rows {
            view.handle(key(KeyCode::Down));
            view.wait_for_search_work();
            assert_eq!((view.point, view.top), (press + 1, 0), "press {press}");
        }
        // At the bottom edge each press scrolls one line.
        for press in 1..=3 {
            view.handle(key(KeyCode::Down));
            view.wait_for_search_work();
            assert_eq!(view.point, rows + press);
            assert_eq!(view.top, press);
            assert_eq!(view.visible_row() - view.top, rows - 1);
        }
        // Up walks back to the top edge without scrolling, then scrolls.
        for _ in 1..rows {
            view.handle(key(KeyCode::Up));
            view.wait_for_search_work();
            assert_eq!(view.top, 3);
        }
        assert_eq!(view.visible_row(), view.top);
        view.handle(key(KeyCode::Up));
        view.wait_for_search_work();
        assert_eq!((view.point, view.top), (3, 2));
        // The drawn rows start at the top line and point is on screen. A
        // file without symbols never shows a header (decision-header-bof).
        let mut canvas = Canvas::default();
        canvas.begin_frame(80, 24);
        view.draw(&mut canvas).unwrap();
        assert_eq!(canvas.row_text(0).trim_end(), "// line 3");
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn source_page_keys_move_point_and_wheel_keeps_it_on_screen() {
        let (path, mut view) = numbered_source_view("point-page", 200);
        let key = |code| Event::Key(KeyEvent::new(code, KeyModifiers::NONE));
        let rows = view.viewport();
        let half = half_page(rows);
        view.handle(key(KeyCode::PageDown));
        view.wait_for_search_work();
        assert_eq!((view.point, view.top), (1 + half, 0));
        view.handle(key(KeyCode::PageDown));
        view.wait_for_search_work();
        assert_eq!(view.point, 1 + 2 * half);
        assert_eq!(view.visible_row() - view.top, rows - 1);
        // A coalesced key burst follows the same rule as single keys.
        view.apply_scroll_burst(super::super::ScrollBurst::Line(-1), -1);
        assert_eq!(view.point, 2 * half);
        // The wheel scrolls the view; point stays on its line while visible
        // and is pulled onto the edge row once it would leave.
        let (point, top) = (view.point, view.top);
        view.apply_scroll_burst(super::super::ScrollBurst::Wheel(-1, 3), -1);
        assert_eq!((view.point, view.top), (point, top - 1));
        view.scroll(40);
        assert_eq!(view.top, top + 39);
        assert_eq!(view.visible_row(), view.top);
        view.scroll(-30);
        assert_eq!(view.visible_row(), view.top + rows - 1);
        // Point on the last line shows the end-of-file padding.
        view.handle(key(KeyCode::Char('G')));
        view.wait_for_search_work();
        view.handle(key(KeyCode::Up));
        view.wait_for_search_work();
        view.handle(key(KeyCode::Down));
        view.wait_for_search_work();
        assert_eq!((view.point, view.top), (200, view.max_top()));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn source_edges_and_recentre_follow_the_document_rules() {
        let (path, mut view) = numbered_source_view("point-edges-small", 200);
        let key = |code| Event::Key(KeyEvent::new(code, KeyModifiers::NONE));
        let control_l = Event::Key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL));
        // A window under twelve rows still shows the end padding at `G`,
        // as a document's `End` does.
        view.resize(80, 10);
        let rows = view.viewport();
        view.handle(key(KeyCode::Char('G')));
        view.wait_for_search_work();
        assert_eq!((view.point, view.top), (200, view.max_top()));
        assert_eq!(view.max_top(), super::super::eof_max_top(0, 200, rows));
        assert_eq!(view.marks.last().unwrap().line, 1, "G leaves a mark");
        view.handle(key(KeyCode::Char('g')));
        view.wait_for_search_work();
        assert_eq!((view.point, view.top), (1, 0));
        assert_eq!(view.marks.last().unwrap().line, 200);
        // `C-l` cycles middle, top, bottom; any other key restarts it.
        view.resize(80, 24);
        let rows = view.viewport();
        view.go_to(100);
        view.handle(control_l.clone());
        view.wait_for_search_work();
        assert_eq!(view.top, 99 - rows / 2);
        view.handle(control_l.clone());
        view.wait_for_search_work();
        assert_eq!(view.top, 99);
        view.handle(key(KeyCode::Down));
        view.wait_for_search_work();
        view.handle(key(KeyCode::Up));
        view.wait_for_search_work();
        view.handle(control_l);
        view.wait_for_search_work();
        assert_eq!(view.top, 99 - rows / 2, "a key restarts the cycle");
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn symbol_tree_moves_by_its_rows_siblings_and_parents() {
        let path = std::env::temp_dir()
            .join(format!("ov-source-tree-motion-{}", std::process::id()))
            .with_extension("rs");
        let mut source = String::from("mod a {\n    fn one() {}\n    fn two() {}\n}\n");
        for index in 0..40 {
            source.push_str(&format!("fn f{index}() {{}}\n"));
        }
        std::fs::write(&path, source).unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: Some(1),
            search: None,
            column: None,
        };
        let mut view = SourceView::open(&link, 80, 16).unwrap();
        view.wait_for_outline();
        assert!(view.outline_ready);
        let key = |code| Event::Key(KeyEvent::new(code, KeyModifiers::NONE));
        view.handle(key(KeyCode::Char('t')));
        view.wait_for_search_work();
        if !view.tree_only() {
            view.handle(key(KeyCode::Char('t')));
            view.wait_for_search_work();
        }
        assert_eq!(view.tree.cursor, 0);
        let rows = view.tree_rows();
        let last = view.outline.len() - 1;
        let mut press = |code| {
            view.handle(key(code));
            view.wait_for_search_work();
            (view.tree.cursor, view.tree.top)
        };
        assert_eq!(press(KeyCode::Char('k')).0, 1);
        assert_eq!(press(KeyCode::Char('l')).0, 2, "sibling");
        assert_eq!(press(KeyCode::Char('l')).0, 2, "no sibling after the last");
        assert_eq!(press(KeyCode::Char('u')).0, 0, "parent");
        assert_eq!(press(KeyCode::Char('l')).0, 3, "top-level sibling");
        assert_eq!(press(KeyCode::Char('h')).0, 0);
        assert_eq!(press(KeyCode::PageDown), (half_page(rows), 0));
        assert_eq!(press(KeyCode::Char(' ')).0, half_page(rows) + rows);
        assert_eq!(press(KeyCode::Char('G')), (last, last + 1 - rows));
        assert_eq!(press(KeyCode::Char('g')), (0, 0));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn source_isearch_keeps_point_visible_when_prompt_appears() {
        let path = std::env::temp_dir()
            .join(format!("ov-source-search-start-{}", std::process::id()))
            .with_extension("rs");
        std::fs::write(&path, "fn line() {}\n".repeat(30)).unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: None,
            search: None,
            column: None,
        };
        let mut view = SourceView::open(&link, 80, 12).unwrap();
        view.point = view.top + view.viewport();
        let point = view.point;
        view.start_search(false);
        assert_eq!(view.point, point);
        assert!(view.point <= view.top + view.viewport());
        assert_eq!(view.picker_rows(), 4);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn source_search_and_symbol_picker_page_half_the_list() {
        let source = "fn line() {}\n".repeat(60);
        let (mut view, path) = open_ready("page-keys", "rs", &source, Some(1));
        let event_for = |minor, key: KeyEvent, command| {
            let mut keymap = Keymap::document_defaults();
            keymap.set_modes(&crate::mode::RUST_MODE, &[Mode::Minibuffer, minor], &[]);
            assert_eq!(keymap.feed(key), Resolution::Command(command));
            key
        };
        view.start_search(false);
        for ch in "line".chars() {
            key(&mut view, KeyCode::Char(ch), KeyModifiers::NONE);
        }
        let half = half_page(view.picker_rows());
        let search = |view: &SourceView| {
            let search = view.search().unwrap();
            assert!(search.matches.len() > 3 * half);
            search.selected
        };
        let start = search(&view);
        let query = view.search().unwrap().query.clone();
        assert!(view.named_input_command(Command::HalfPageDown));
        assert_eq!(search(&view), start + half);
        assert!(view.named_input_command(Command::HalfPageUp));
        assert_eq!(search(&view), start);
        let down = event_for(
            Mode::Isearch,
            KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE),
            Command::HalfPageDown,
        );
        view.handle(Event::Key(down));
        view.wait_for_search_work();
        assert_eq!(search(&view), start + half);
        assert_eq!(view.search().unwrap().query, query);
        let up = event_for(
            Mode::Isearch,
            KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE),
            Command::HalfPageUp,
        );
        view.handle(Event::Key(up));
        view.wait_for_search_work();
        assert_eq!(search(&view), start);
        key(&mut view, KeyCode::PageDown, KeyModifiers::NONE);
        assert_eq!(search(&view), start + half);
        key(&mut view, KeyCode::PageUp, KeyModifiers::NONE);
        assert_eq!(search(&view), start);
        let cursor = view.search().unwrap().input_cursor;
        key(&mut view, KeyCode::Down, KeyModifiers::NONE);
        let home = event_for(
            Mode::Isearch,
            KeyEvent::new(KeyCode::Home, KeyModifiers::NONE),
            Command::SelectionStart,
        );
        view.handle(Event::Key(home));
        view.wait_for_search_work();
        assert_eq!(search(&view), 0);
        assert_eq!(view.search().unwrap().query, query);
        assert_eq!(view.search().unwrap().input_cursor, cursor);
        let end = event_for(
            Mode::Isearch,
            KeyEvent::new(KeyCode::End, KeyModifiers::NONE),
            Command::SelectionEnd,
        );
        view.handle(Event::Key(end));
        view.wait_for_search_work();
        let last = view.search().unwrap().matches.len() - 1;
        assert_eq!(search(&view), last);
        let selected = search(&view);
        for (key, command, expected_cursor) in [
            (
                KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL),
                Command::InputStart,
                0,
            ),
            (
                KeyEvent::new(KeyCode::Char('e'), KeyModifiers::CONTROL),
                Command::InputEnd,
                query.chars().count(),
            ),
        ] {
            let event = event_for(Mode::Isearch, key, command);
            view.handle(Event::Key(event));
            view.wait_for_search_work();
            assert_eq!(search(&view), selected);
            assert_eq!(view.search().unwrap().input_cursor, expected_cursor);
        }
        key(&mut view, KeyCode::Esc, KeyModifiers::NONE);
        key(&mut view, KeyCode::Char('t'), KeyModifiers::ALT);
        let half = half_page(view.picker_rows());
        assert!(view.picker.as_ref().unwrap().matches.len() > 3 * half);
        let query = view.picker.as_ref().unwrap().query.clone();
        assert!(view.named_input_command(Command::HalfPageDown));
        assert_eq!(view.picker.as_ref().unwrap().selected, half);
        assert!(view.named_input_command(Command::HalfPageUp));
        assert_eq!(view.picker.as_ref().unwrap().selected, 0);
        let down = event_for(
            Mode::HeadingSearch,
            KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE),
            Command::HalfPageDown,
        );
        view.handle(Event::Key(down));
        view.wait_for_search_work();
        assert_eq!(view.picker.as_ref().unwrap().selected, half);
        assert_eq!(view.picker.as_ref().unwrap().query, query);
        let up = event_for(
            Mode::HeadingSearch,
            KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE),
            Command::HalfPageUp,
        );
        view.handle(Event::Key(up));
        view.wait_for_search_work();
        assert_eq!(view.picker.as_ref().unwrap().selected, 0);
        key(&mut view, KeyCode::PageDown, KeyModifiers::NONE);
        assert_eq!(view.picker.as_ref().unwrap().selected, half);
        let picker_cursor = view.picker.as_ref().unwrap().input_cursor;
        let home = event_for(
            Mode::HeadingSearch,
            KeyEvent::new(KeyCode::Home, KeyModifiers::NONE),
            Command::SelectionStart,
        );
        view.handle(Event::Key(home));
        view.wait_for_search_work();
        assert_eq!(view.picker.as_ref().unwrap().selected, 0);
        let last = view.picker.as_ref().unwrap().matches.len() - 1;
        let end = event_for(
            Mode::HeadingSearch,
            KeyEvent::new(KeyCode::End, KeyModifiers::NONE),
            Command::SelectionEnd,
        );
        view.handle(Event::Key(end));
        view.wait_for_search_work();
        assert_eq!(view.picker.as_ref().unwrap().selected, last);
        assert_eq!(view.picker.as_ref().unwrap().input_cursor, picker_cursor);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn restarting_symbol_picker_clears_query_without_replacing_its_origin() {
        let (mut view, path) = open_ready(
            "restart-symbol-picker",
            "rs",
            "fn first() {}\nfn second() {}\n",
            Some(1),
        );
        let origin = view.current_mark();
        view.start_symbol_picker();
        let layout = view.picker.as_ref().unwrap().layout.clone();
        for ch in "second".chars() {
            assert!(view.search_input_command(
                None,
                Some(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE)),
                None,
            ));
        }
        assert_eq!(view.point, 2, "the query previews its matching symbol");
        assert!(view.search_input_command(
            Some(Command::SearchHeadings),
            Some(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::ALT)),
            None,
        ));
        let picker = view.picker.as_ref().unwrap();
        assert!(picker.query.is_empty());
        assert_eq!(picker.origin, origin);
        assert!(picker.layout == layout);
        assert!(view.search_input_command(Some(Command::MenuCancel), None, None));
        assert!(view.picker.is_none());
        assert_eq!(view.current_mark(), origin);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn bare_urls_in_source_comments_are_links() {
        let targets = |raw: &str| -> Vec<(usize, usize, String)> {
            CommentLinks::parse(raw, 0)
                .hits(0, 0)
                .map(|hit| (hit.start, hit.end, hit.target))
                .collect()
        };
        assert_eq!(
            targets("// see https://example.com/rs"),
            [(7, 29, "https://example.com/rs".to_owned())]
        );
        // Sentence punctuation and a closing bracket stay outside the link.
        assert_eq!(
            targets("# (see http://x.org/a).")[0].2,
            "http://x.org/a".to_owned()
        );
        assert_eq!(
            targets("/* https://x.org/a(b) */")[0].2,
            "https://x.org/a(b)"
        );
        // Code is not a comment; a scheme glued to a word is not a URL.
        assert!(targets("let u = \"https://x.org\";").is_empty());
        assert!(targets("// xhttps://x.org").is_empty());
        // A bracket link's own URL is not a second link, and both forms mix.
        let mixed = targets("// [[https://a.org][a]] and https://b.org, [[file:c.org]]");
        assert_eq!(
            mixed.iter().map(|hit| hit.2.as_str()).collect::<Vec<_>>(),
            ["https://a.org", "https://b.org", "file:c.org"]
        );
        // An unclosed bracket does not hide a URL after it.
        assert_eq!(targets("// [[ open https://x.org")[0].2, "https://x.org");
        // Tabs move the link to the canvas's tab stop.
        assert_eq!(targets("\t// https://x.org")[0].0, 11);
    }

    #[test]
    fn source_enter_uses_link_under_point_then_first_link_on_displayed_row() {
        use super::super::buffer::LineLinks;

        let raw =
            "# prefix \u{1b}[31m[[file:first.org][first]] and [[file:second.org][second]] end\nplain\n";
        let (mut view, path) = open_ready("enter-link", "txt", raw, None);
        view.set_source_column(1, raw.find("second").unwrap() + 1);
        view.sync_point_part();
        assert_eq!(
            view.enter_link().map(|link| link.target),
            Some("file:second.org".to_owned())
        );
        view.set_source_column(1, raw.find("prefix").unwrap() + 1);
        view.sync_point_part();
        assert_eq!(
            view.enter_link().map(|link| link.target),
            Some("file:first.org".to_owned()),
        );
        view.resize(28, 24);
        view.set_source_column(1, raw.find("second]]").unwrap() + "second]]".len() + 1);
        view.sync_point_part();
        assert_eq!(
            view.enter_link().map(|link| link.target),
            Some("file:second.org".to_owned()),
            "the fallback link follows point's wrapped display row"
        );
        view.go_to(1);
        assert!(
            view.enter_link().is_some(),
            "the first wrapped row has a link"
        );
        view.go_to(2);
        assert!(view.enter_link().is_none(), "an unlinked line stays idle");
        let mut keymap = Keymap::document_defaults();
        keymap.set_modes(&crate::mode::TEXT_MODE, &[], &[]);
        assert_eq!(
            keymap.feed(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            Resolution::Command(Command::OrgEnter)
        );
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_source_view_finds_bare_urls_in_comment_lines_only() {
        let path = std::env::temp_dir()
            .join(format!("ov-source-bare-url-{}", std::process::id()))
            .with_extension("rs");
        std::fs::write(
            &path,
            "// see https://example.com/rs.\nlet u = \"https://x.org\";\nfn main() {}\n",
        )
        .unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: Some(1),
            search: None,
            column: None,
        };
        let mut view = SourceView::open(&link, 80, 12).unwrap();
        let hits = view.comment_link_line(1).unwrap().links.clone();
        assert_eq!(hits[0].target, "https://example.com/rs");
        assert!(view.comment_link_line(2).is_none());
        assert!(view.comment_link_line(3).is_none());
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn org_link_in_source_comment_shows_its_label_and_is_clickable() {
        let path = std::env::temp_dir()
            .join(format!("ov-source-comment-link-{}", std::process::id()))
            .with_extension("rs");
        std::fs::write(
            &path,
            concat!(
                "// See [[file:other.org::*Target][the target]].\n",
                "\tx(); // tab\t[[file:x.org][x]] tail\n",
                "let u = \"http://example.com\"; w = v[[1]];\n",
                " * heading-like [[file:y.org][y]] in a docstring\n",
                "fn main() {}\n",
            ),
        )
        .unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: Some(1),
            search: None,
            column: None,
        };
        let mut view = SourceView::open(&link, 80, 12).unwrap();
        view.wait_for_outline();
        let first_row = view.frame_layout().rects.body.y;
        let hits: Vec<LinkHit> = view.comment_link_line(1).unwrap().hits(1, 0).collect();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].target, "file:other.org::*Target");
        // Only the label is drawn: `// See the target.`
        assert_eq!((hits[0].start, hits[0].end), (7, 17));
        // A tab before the link moves it to the same stop the canvas uses.
        let tabbed = view.comment_link_line(2).unwrap().clone();
        assert_eq!(tabbed.links[0].target, "file:x.org");
        assert_eq!(tabbed.links[0].columns, 24..25);
        // `//` in a URL is not a comment, so `v[[1]]` stays code.
        assert!(view.comment_link_line(3).is_none());
        assert_eq!(
            view.comment_link_line(4).unwrap().links[0].target,
            "file:y.org"
        );

        let comment = "\x1b[38;2;117;113;94m";
        let bat_row = format!("{comment}// See [[file:other.org::*Target][the target]].\x1b[0m");
        let styled = view.comment_link_line(1).unwrap().style(&bat_row);
        assert_eq!(ov_text::strip_ansi(&styled), "// See the target.");
        assert!(styled.starts_with(&format!("{comment}// See {}the target", super::faces::LINK)));
        assert!(styled.contains(&format!("target\x1b[0m{comment}.")));
        let mut row = Canvas::new(80, 1);
        row.text(
            0,
            0,
            &tabbed.style("\tx(); // tab\t[[file:x.org][x]] tail"),
            79,
        );
        let tab_row = row.row_text(0);
        assert_eq!(tab_row.trim_end(), "        x(); // tab     x tail");
        assert_eq!(tab_row.rfind("x ").unwrap(), tabbed.links[0].columns.start);

        view.cache.insert(0, Arc::new(vec![bat_row.clone()]));
        let mut frame = Canvas::new(200, 60);
        view.draw(&mut frame).unwrap();
        let rows = frame.text_rows();
        assert!(rows.iter().any(|row| row.starts_with("// See the target.")));
        assert!(!rows.iter().any(|row| row.contains("[[file")));
        let row = rows
            .iter()
            .position(|row| row.contains(" * heading-like y in a docstring"))
            .unwrap();
        let start = rows[row].find(" y ").unwrap() + 1;
        let link = frame.row(row)[start];
        assert_eq!(link.glyph, 'y' as u32);
        assert_eq!(
            link.attrs,
            ov_render::Face::BOLD | ov_render::Face::UNDERLINE
        );
        assert_eq!(frame.palette.rgb_of(link.fg), Some([81, 175, 239]));
        assert_eq!(frame.row(row)[start + 1].attrs, 0);
        assert!(view
            .visible_links
            .iter()
            .any(|hit| hit.row == row && hit.start == start && hit.end == start + 1));
        assert!(rows.iter().any(|row| row.contains("w = v[[1]];")));
        view.handle(Event::Mouse(crossterm::event::MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: hits[0].start as u16,
            row: first_row as u16,
            modifiers: KeyModifiers::NONE,
        }));
        view.wait_for_search_work();
        assert_eq!(
            view.take_pending_link(),
            Some(("file:other.org::*Target".to_owned(), false))
        );
        view.handle(Event::Mouse(crossterm::event::MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: (hits[0].end - 1) as u16,
            row: first_row as u16,
            modifiers: KeyModifiers::ALT,
        }));
        view.wait_for_search_work();
        assert_eq!(
            view.take_pending_link(),
            Some(("file:other.org::*Target".to_owned(), true))
        );
        view.handle(Event::Mouse(crossterm::event::MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: hits[0].end as u16,
            row: first_row as u16,
            modifiers: KeyModifiers::NONE,
        }));
        view.wait_for_search_work();
        assert_eq!(view.take_pending_link(), None);

        // A click moves the hover with no pointer motion: hover the first
        // link, then click the second.
        let second = LinkHit {
            anchor: false,
            row: 2,
            start: 10,
            end: 20,
            target: "file:y.org".to_owned(),
            prepared_offset: None,
        };
        view.visible_links.push(second.clone());
        let at = |kind, column: usize, row: usize| {
            Event::Mouse(crossterm::event::MouseEvent {
                kind,
                column: column as u16,
                row: row as u16,
                modifiers: KeyModifiers::NONE,
            })
        };
        view.handle(at(MouseEventKind::Moved, hits[0].start, first_row));
        view.wait_for_search_work();
        assert_eq!(
            view.hovered_link,
            Some((first_row, hits[0].start, hits[0].end))
        );
        view.handle(at(MouseEventKind::Down(MouseButton::Left), 12, 2));
        view.wait_for_search_work();
        assert_eq!(view.hovered_link, Some((2, 10, 20)));
        assert_eq!(view.take_pending_link().unwrap().0, "file:y.org");
        // A click off every link clears it.
        view.handle(at(MouseEventKind::Down(MouseButton::Left), 70, 5));
        view.wait_for_search_work();
        assert_eq!(view.hovered_link, None);

        // Isearch sees the displayed link label, not its hidden target.
        view.handle(Event::Key(KeyEvent::new(
            KeyCode::Char('/'),
            KeyModifiers::NONE,
        )));
        view.wait_for_search_work();
        for ch in "target".chars() {
            view.handle(Event::Key(KeyEvent::new(
                KeyCode::Char(ch),
                KeyModifiers::NONE,
            )));
            view.wait_for_search_work();
        }
        assert_eq!(view.search().unwrap().matches, vec![1]);
        view.search_mut().unwrap().query = "file:other".into();
        view.refresh_search();
        view.wait_for_search_work();
        assert!(view.search().unwrap().matches.is_empty());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn linked_header_keeps_accepted_cells_after_projection_and_styling() {
        use super::super::{
            buffer_store::{BufferStore, Provisional},
            motion::CursorWindow,
            presenter::ScreenPresenter,
        };
        let raw = "* org-view :: [[id:active][active:2]] tail\nbody\n";
        let link = FileLink {
            path: PathBuf::from("cards:org-view/list.org"),
            revision: None,
            line: None,
            search: None,
            column: None,
        };
        for width in [100, 54, 16] {
            let resource = crate::resource::ResourceData::new(raw.as_bytes().to_vec(), None);
            let mut view = SourceView::from_resource(
                &link,
                &crate::mode::PROG_MODE,
                width,
                30,
                None,
                resource.clone(),
            )
            .unwrap();
            view.wait_for_first_viewport(&WorkerPermit::for_test())
                .unwrap();
            let mut store = BufferStore::default();
            let registered = store
                .register(
                    Provisional {
                        key: (link.path.clone(), None).into(),
                        payload: (),
                    },
                    &crate::mode::PROG_MODE,
                )
                .unwrap();
            let runtime = registered.lease.runtime();
            store.admit_resource(runtime, resource).unwrap();
            store.activate(runtime).unwrap();
            let mut canvas = Canvas::new(width, 30);
            let mut presenter = ScreenPresenter::default();
            for preparation in 0..3 {
                if preparation > 0 {
                    view.cache.insert(
                        0,
                        Arc::new(vec![format!(
                            "\x1b[31m{}\x1b[0m",
                            raw.lines().next().unwrap()
                        )]),
                    );
                    view.partial.remove(&0);
                    view.literal_styled[0] = false;
                    if preparation == 2 {
                        // Exercise the same worker used for large physical rows
                        // without making the fixture's content artificially huge.
                        view.prepare_large_literal_style(1);
                        view.wait_until("linked header worker styling", |view| {
                            view.literal_style_job.is_none() && view.literal_styled[0]
                        });
                    }
                }
                view.put_character_point(0);
                canvas.begin_frame(width, 30);
                canvas.positions.buffer = Some(runtime.buffer);
                view.draw(&mut canvas).unwrap();
                presenter
                    .present(&mut std::io::sink(), &mut canvas)
                    .unwrap();
                let witness = view.position_witness(runtime.buffer, view.frame_layout());
                let hit = view.character_hit().unwrap();
                let target = canvas
                    .positions
                    .cell_for_hit(&witness, hit)
                    .expect("header prefix has an accepted cell");
                let state = super::super::cursor_motion::CursorState {
                    target,
                    goal_column: None,
                };
                assert!(matches!(
                    super::super::cursor_motion::move_cursor(
                        &canvas.positions,
                        &witness,
                        &state,
                        super::super::cursor_motion::CursorCommand::ForwardCell,
                        None
                    ),
                    super::super::cursor_motion::Outcome::Moved { .. }
                ));
                let label = raw.find("active:2").unwrap();
                let close = raw.find("]]").unwrap();
                for byte in [label, close - 1, close + 2] {
                    view.put_character_point(byte);
                    canvas.begin_frame(width, 30);
                    canvas.positions.buffer = Some(runtime.buffer);
                    view.draw(&mut canvas).unwrap();
                    presenter
                        .present(&mut std::io::sink(), &mut canvas)
                        .unwrap();
                    let witness = view.position_witness(runtime.buffer, view.frame_layout());
                    let target = canvas
                        .positions
                        .cell_for_hit(&witness, view.character_hit().unwrap())
                        .expect("label and suffix retain accepted cells");
                    let outcome = super::super::cursor_motion::move_cursor(
                        &canvas.positions,
                        &witness,
                        &super::super::cursor_motion::CursorState {
                            target,
                            goal_column: None,
                        },
                        super::super::cursor_motion::CursorCommand::ForwardCell,
                        None,
                    );
                    let super::super::cursor_motion::Outcome::Moved { stop, .. } = outcome else {
                        panic!("linked content motion has a proved next cell");
                    };
                    assert_eq!(
                        stop.target.hit.byte,
                        if byte == close - 1 {
                            close + 2
                        } else {
                            byte + 1
                        }
                    );
                }
                view.put_character_point(0);
                let search = view.search_projection(1);
                assert!(search
                    .row_for_raw_byte(0, crate::document::Affinity::Before)
                    .is_some());
            }
            for _ in 0..3 {
                canvas.begin_frame(width, 30);
                canvas.positions.buffer = Some(runtime.buffer);
                view.draw(&mut canvas).unwrap();
                presenter
                    .present(&mut std::io::sink(), &mut canvas)
                    .unwrap();
            }
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                for _ in 0..4 {
                    canvas.begin_frame(width, 30);
                    canvas.positions.buffer = Some(runtime.buffer);
                    view.draw(&mut canvas).unwrap();
                    presenter
                        .present(&mut std::io::sink(), &mut canvas)
                        .unwrap();
                }
            });
            // Existing link-hit collection clones one target per projected
            // header row per frame; the new producer proof adds no warm work.
            assert!(
                allocations <= 4 * view.literal_lines[0].rows.len() as u64,
                "warm linked header at {width} columns: {allocations}"
            );
        }
    }

    #[test]
    fn fundamental_preserves_org_syntax_and_offers_no_source_links() {
        use super::super::{
            buffer::LineLinks,
            buffer_store::{BufferStore, Provisional},
            motion::CursorWindow,
            presenter::ScreenPresenter,
        };
        let raw = "* [[file:target.org][label]] /italic/ =code=\nbody\n";
        let link = FileLink {
            path: PathBuf::from("cards:org-view/list.org"),
            revision: None,
            line: None,
            search: None,
            column: None,
        };
        for width in [100, 54, 16] {
            let resource = crate::resource::ResourceData::new(raw.as_bytes().to_vec(), None);
            let mut view = SourceView::from_resource(
                &link,
                &crate::mode::FUNDAMENTAL_MODE,
                width,
                30,
                None,
                resource.clone(),
            )
            .unwrap();
            view.wait_for_first_viewport(&WorkerPermit::for_test())
                .unwrap();
            assert_eq!(
                view.literal_lines[0]
                    .rows
                    .iter()
                    .map(|row| ov_text::strip_ansi(&row.text))
                    .collect::<String>(),
                raw.lines().next().unwrap()
            );
            assert!(view.comment_links.is_empty());
            // No candidate scan or index is needed without comment-link syntax.
            assert!(view.buffer.link_candidates.is_empty());
            assert!(!view.buffer.may_hold_link(1));
            let mut store = BufferStore::default();
            let registered = store
                .register(
                    Provisional {
                        key: (link.path.clone(), None).into(),
                        payload: (),
                    },
                    &crate::mode::FUNDAMENTAL_MODE,
                )
                .unwrap();
            let runtime = registered.lease.runtime();
            store.admit_resource(runtime, resource).unwrap();
            store.activate(runtime).unwrap();
            let mut canvas = Canvas::new(width, 30);
            let mut presenter = ScreenPresenter::default();
            for byte in [
                0,
                raw.find("[[").unwrap(),
                raw.find("label").unwrap(),
                raw.find("]]").unwrap(),
            ] {
                view.put_character_point(byte);
                canvas.begin_frame(width, 30);
                canvas.positions.buffer = Some(runtime.buffer);
                view.draw(&mut canvas).unwrap();
                presenter
                    .present(&mut std::io::sink(), &mut canvas)
                    .unwrap();
                assert!(view.visible_links.is_empty());
                assert!(view.link_at_point().is_none());
                assert!(view.first_link_on_line().is_none());
                let witness = view.position_witness(runtime.buffer, view.frame_layout());
                let hit = view.character_hit().unwrap();
                let target = canvas
                    .positions
                    .accepted_cursor(&witness, hit)
                    .and_then(|(column, row)| canvas.positions.nearest_cell(&witness, row, column))
                    .expect("literal point uses its accepted cursor cell, including wrap affinity");
                let outcome = super::super::cursor_motion::move_cursor(
                    &canvas.positions,
                    &witness,
                    &super::super::cursor_motion::CursorState {
                        target,
                        goal_column: None,
                    },
                    super::super::cursor_motion::CursorCommand::ForwardCell,
                    None,
                );
                let super::super::cursor_motion::Outcome::Moved { stop, .. } = outcome else {
                    panic!("literal source has next cell");
                };
                assert_eq!(stop.target.hit.byte, byte + 1, "width {width}, byte {byte}");
            }
            let search = view.search_projection(1);
            assert_eq!(search.plain, raw.lines().next().unwrap());
        }
    }

    #[test]
    fn comment_links_hide_brackets_and_described_targets() {
        let shown = |raw: &str| {
            let links = CommentLinks::parse(raw, 0);
            let text = links.style(raw);
            let labels: Vec<(String, String)> = links
                .links
                .iter()
                .map(|link| (raw[link.shown.clone()].to_owned(), link.target.clone()))
                .collect();
            (ov_text::strip_ansi(&text), labels)
        };
        // A link without a description shows its target, one with an empty
        // description too; a bare URL shows as typed.
        assert_eq!(
            shown("// [[file:c.org]], [[file:d.org][]] and https://b.org"),
            (
                "// file:c.org, file:d.org and https://b.org".to_owned(),
                vec![
                    ("file:c.org".to_owned(), "file:c.org".to_owned()),
                    ("file:d.org".to_owned(), "file:d.org".to_owned()),
                    ("https://b.org".to_owned(), "https://b.org".to_owned()),
                ]
            )
        );
        // Wide characters in a label keep display columns and source bytes apart.
        let links = CommentLinks::parse("# 表 [[https://a.org/x][日本]] end", 0);
        assert_eq!(links.links[0].columns, 5..9);
        assert_eq!(
            ov_text::strip_ansi(&links.style("# 表 [[https://a.org/x][日本]] end")),
            "# 表 日本 end"
        );
        // Code is not rewritten.
        assert!(CommentLinks::parse("let v = w[[1]];", 0).is_empty());
    }

    #[test]
    fn linked_row_keeps_typed_syntax_while_only_typed_rows_are_ready() {
        let raw = "fn a() {} // See [[file:o.org][the label]] end";
        let (mut view, path) =
            open_ready("label-typed", "rs", &format!("{raw}\nfn b() {{}}\n"), None);
        view.wait_until("typed syntax chunk", |view| {
            view.typed_cache.contains_key(&0)
        });
        // Only typed rows are ready: bat's ANSI rows are not.
        view.cache.clear();
        let mut frame = Canvas::new(80, 24);
        view.draw(&mut frame).unwrap();
        let rows = frame.text_rows();
        let linked = rows
            .iter()
            .position(|row| row.starts_with("fn a() {} // See the label end"))
            .unwrap();
        assert!(!rows
            .iter()
            .any(|row| row.contains("[[") || row.contains("o.org")));
        let plain = rows
            .iter()
            .position(|row| row.starts_with("fn b() {}"))
            .unwrap();
        // The keyword before the comment keeps its syntax colour.
        let keyword = frame.row(linked)[0];
        assert_ne!(keyword.fg, canvas::DEFAULT_COLOR);
        assert_eq!(keyword.fg, frame.row(plain)[0].fg);
        // The comment is coloured, and the label alone carries the link face.
        let comment = frame.row(linked)["fn a() {} //".len() - 1];
        assert_ne!(comment.fg, canvas::DEFAULT_COLOR);
        frame.text_face(23, 0, "x", 1, &faces::LINK);
        let link = frame.row(23)[0];
        let start = "fn a() {} // See ".len();
        for column in 0..rows[linked].trim_end().len() {
            let cell = frame.row(linked)[column];
            let on_label = (start..start + "the label".len()).contains(&column);
            assert_eq!(
                cell.fg == link.fg && cell.attrs == link.attrs,
                on_label,
                "column {column}"
            );
        }
        // Hits cover the drawn label.
        let hits: Vec<_> = view.comment_link_line(1).unwrap().hits(0, 0).collect();
        assert_eq!(
            (hits[0].start, hits[0].end),
            (start, start + "the label".len())
        );
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn an_unselected_source_window_hovers_the_link_under_the_pointer() {
        use super::buffer::LinkHover;
        let raw = "// See [[file:o.org][label]] then x";
        let (mut view, path) =
            open_ready("other-hover", "rs", &format!("{raw}\nfn a() {{}}\n"), None);
        // Placed as the right-hand window of a split, not selected.
        let mut layout = view.frame_layout().placed(super::super::window::Placement {
            x: 61,
            frame_width: 61 + 80,
        });
        layout.active = false;
        let mut canvas = Canvas::new(61 + 80, 24);
        view.draw_in(&mut canvas, layout, Instant::now()).unwrap();
        let hit = view.visible_links[0].clone();
        let routed = |column: usize| {
            layout
                .route_mouse(MouseEvent {
                    kind: MouseEventKind::Moved,
                    column: (61 + column) as u16,
                    row: (layout.rects.total.y + hit.row) as u16,
                    modifiers: KeyModifiers::NONE,
                })
                .unwrap()
        };
        let on = routed(9);
        assert!(view.hover_link(on.event, layout, on.target));
        assert_eq!(view.hovered_link, Some((hit.row, 7, 12)));
        assert_eq!(view.link_hover_echo(), Some("file:o.org"));
        // The highlight is drawn in the unselected window.
        view.draw_in(&mut canvas, layout, Instant::now()).unwrap();
        assert_eq!(
            super::super::current_line::cell_background(
                &canvas,
                layout.rects.total.y + hit.row,
                61 + 9,
            ),
            faces::LINK_HOVER.bg
        );
        // Motion along the hovered link changes nothing and allocates
        // nothing.
        let along = [routed(9), routed(10), routed(11)];
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for at in along {
                assert!(!view.hover_link(at.event, layout, at.target));
            }
        });
        assert_eq!(allocations, 0);
        assert_eq!(view.link_hover_echo(), Some("file:o.org"));
        view.set_echo_message("Later notice".to_owned());
        assert!(view.hover_link(on.event, layout, on.target));
        assert_eq!(view.link_hover_echo(), Some("file:o.org"));
        assert!(!view.hover_link(on.event, layout, on.target));
        view.visible_links[0].target = "file:new.org".to_owned();
        assert!(view.hover_link(on.event, layout, on.target));
        assert_eq!(view.link_hover_echo(), Some("file:new.org"));
        assert!(!view.hover_link(on.event, layout, on.target));
        view.visible_links[0].target = "file:o.org".to_owned();
        assert!(view.hover_link(on.event, layout, on.target));
        let off = routed(14);
        assert!(view.hover_link(off.event, layout, off.target));
        assert_eq!(view.link_hover_echo(), None);
        assert!(view.hover_link(on.event, layout, on.target));
        assert!(view.clear_link_hover());
        assert_eq!((view.hovered_link, view.echo_message()), (None, None));
        assert!(!view.clear_link_hover());
        // The selected window's mouse path maps the pointer through the same
        // helper: the link's first painted column, shifted by the window.
        assert_eq!(
            link_pointer(on.event, layout, on.target).map(|mouse| mouse.column),
            Some(9)
        );
        super::buffer::check_clear_link_hover(&mut view);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_click_on_a_link_label_maps_to_its_source_column() {
        let raw = "// See [[file:o.org][label]] then x";
        let links = CommentLinks::parse(raw, 0);
        // Drawn `// See label then x`: `l` at 7, the space after at 12.
        let column = |screen| char_column_at(raw, &links.hidden, screen);
        assert_eq!(column(7), raw.find("label").unwrap() + 1);
        assert_eq!(column(11), raw.find("l]]").unwrap() + 1);
        assert_eq!(column(12), raw.find("]] then").unwrap() + 3);
        assert_eq!(column(18), raw.len());
        assert_eq!(column(40), raw.len() + 1);

        let (mut view, path) =
            open_ready("label-click", "rs", &format!("{raw}\nfn a() {{}}\n"), None);
        view.draw(&mut Canvas::new(80, 24)).unwrap();
        let layout = view.frame_layout();
        let click_row = view.visible_links[0].row;
        let click = |kind, column: u16| {
            Event::Mouse(MouseEvent {
                kind,
                column,
                row: (layout.rects.total.y + click_row) as u16,
                modifiers: KeyModifiers::NONE,
            })
        };
        // Hover echoes the hidden target and clicks follow it.
        view.handle(click(MouseEventKind::Moved, 9));
        view.wait_for_search_work();
        assert_eq!(view.hovered_link, Some((0, 7, 12)));
        assert_eq!(view.echo_message(), Some("file:o.org"));
        view.handle(click(MouseEventKind::Moved, 14));
        view.wait_for_search_work();
        assert_eq!(view.hovered_link, None);
        assert_eq!(view.echo_message(), None);
        // Moving the text under the pointer drops the hover and its echo.
        view.handle(click(MouseEventKind::Moved, 9));
        view.wait_for_search_work();
        view.handle(click(MouseEventKind::ScrollDown, 9));
        view.wait_for_search_work();
        assert_eq!(view.hovered_link, None);
        assert_eq!(view.echo_message(), None);
        view.draw(&mut Canvas::new(80, 24)).unwrap();
        view.handle(click(MouseEventKind::Down(MouseButton::Left), 11));
        view.wait_for_search_work();
        assert_eq!(
            view.take_pending_link(),
            Some(("file:o.org".to_owned(), false))
        );
        // A click past the link lands on the source character drawn there.
        view.handle(click(MouseEventKind::Down(MouseButton::Left), 13));
        view.wait_for_search_work();
        assert_eq!(view.take_pending_link(), None);
        assert_eq!(view.editor_column(), raw.find("then").unwrap() + 1);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn search_highlights_a_link_label_and_lists_it_as_drawn() {
        let raw = "// See [[file:o.org][the label]] here";
        let (mut view, path) =
            open_ready("label-search", "rs", &format!("fn a() {{}}\n{raw}\n"), None);
        key(&mut view, KeyCode::Char('/'), KeyModifiers::NONE);
        for ch in "label".chars() {
            key(&mut view, KeyCode::Char(ch), KeyModifiers::NONE);
        }
        assert_eq!(view.search().unwrap().matches, vec![2]);
        let mut frame = Canvas::new(80, 24);
        view.draw(&mut frame).unwrap();
        let rows = frame.text_rows();
        // No header row at the top of the file: row 1 draws line 2.
        assert!(rows[1].starts_with("// See the label here"));
        // The match is painted over the drawn label, not the source columns.
        let plain = frame.row(1)[3];
        let label = frame.row(1)["// See the ".len()];
        assert_ne!(label.bg, plain.bg);
        assert_eq!(frame.row(1)["// See the label".len()].bg, plain.bg);
        // The result list draws the row the same way, and its link hit
        // covers the label there.
        let listed = rows
            .iter()
            .position(|row| row.contains("See the label here") && !row.starts_with("//"))
            .unwrap();
        // Columns, not bytes: the selection marker is a wide byte sequence.
        let start = rows[listed][..rows[listed].find("the label").unwrap()]
            .chars()
            .count();
        assert!(view.visible_links.iter().any(|hit| hit.row == listed
            && hit.start == start
            && hit.end == start + "the label".len()));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn linked_rows_redraw_with_a_fixed_allocation_count() {
        let source: String = (0..40)
            .map(|i| {
                format!(
                    "// See [[file:t{i}.org][topic {i}]] and https://x.org/{i}\nfn f{i}() {{}}\n"
                )
            })
            .collect();
        let (mut view, path) = open_ready("label-alloc", "rs", &source, None);
        let mut frame = Canvas::new(80, 24);
        view.draw(&mut frame).unwrap();
        let ((), count) = crate::alloc_count::count_allocations(|| {
            frame.begin_frame(80, 24);
            view.draw(&mut frame).unwrap();
        });
        let linked = view.visible_links.len() / 2;
        assert!(linked >= 10, "fixture should fill the screen with links");
        // Measured 2026-09-29 at 43 for 11 linked rows of two links: per
        // linked row the drawn row and one target per link hit, nothing per
        // plain row.
        assert!(
            count <= 4 + linked as u64 * 4,
            "linked row redraw allocations rose: {count}"
        );
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn linked_rows_over_typed_syntax_redraw_without_a_drawn_row_allocation() {
        let source: String = (0..40)
            .map(|i| {
                format!(
                    "// See [[file:t{i}.org][topic {i}]] and https://x.org/{i}\nfn f{i}() {{}}\n"
                )
            })
            .collect();
        let (mut view, path) = open_ready("label-typed-alloc", "rs", &source, None);
        view.wait_until("typed syntax chunk", |view| {
            view.typed_cache.contains_key(&0)
        });
        let mut counts = Vec::new();
        for bat_ready in [true, false] {
            if !bat_ready {
                view.cache.clear();
            }
            let mut frame = Canvas::new(80, 24);
            view.draw(&mut frame).unwrap();
            let ((), count) = crate::alloc_count::count_allocations(|| {
                frame.begin_frame(80, 24);
                view.draw(&mut frame).unwrap();
            });
            counts.push(count);
        }
        let linked = (view.visible_links.len() / 2) as u64;
        assert!(linked >= 10, "fixture should fill the screen with links");
        // Per linked row only one target per link hit remains: the drawn row
        // is built in a reused buffer, with typed runs or bat's colours alike.
        for count in counts {
            assert!(
                count <= 4 + linked * 2,
                "linked row redraw allocations: {count}"
            );
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn tree_isearch_matches_its_rows_without_contents_or_hidden_qualified_names() {
        for width in [100, 54] {
            let source = format!(
                "mod outer {{\n{}\n}}\n",
                (0..60)
                    .map(|i| format!("fn item_{i}() {{ let body_only = {i}; }}\n"))
                    .collect::<String>()
            );
            let (mut view, path) = open_ready("tree-local-search", "rs", &source, None);
            view.wait_for_outline();
            view.resize(width, 30);
            key(&mut view, KeyCode::Char('t'), KeyModifiers::NONE);
            if !view.tree_only() {
                key(&mut view, KeyCode::Char('t'), KeyModifiers::NONE);
            }
            let origin = view.tree.cursor;
            for (query, count) in [("body_only", 0), ("outer", 1), ("item_59", 1)] {
                key(&mut view, KeyCode::Char('s'), KeyModifiers::CONTROL);
                for ch in query.chars() {
                    key(&mut view, KeyCode::Char(ch), KeyModifiers::NONE);
                }
                assert!(
                    view.search().is_none(),
                    "contents isearch must stay inactive"
                );
                assert_eq!(view.tree_search().unwrap().matches.len(), count, "{query}");
                if query == "item_59" {
                    assert_eq!(view.outline[view.tree.cursor].name, "item_59");
                    assert!(view.tree.top > 0, "an uncached tree row is searchable");
                }
                key(&mut view, KeyCode::Char('g'), KeyModifiers::CONTROL);
                assert!(view.tree_only());
                assert_eq!(view.tree.cursor, origin);
            }
            std::fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn source_tree_search_stays_in_tree_and_cancel_restores_selection() {
        let path = std::env::temp_dir()
            .join(format!("ov-source-tree-search-{}", std::process::id()))
            .with_extension("rs");
        std::fs::write(&path, "mod inner {\n fn first() {}\n fn second() {}\n}\n").unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: Some(2),
            search: None,
            column: None,
        };
        let mut view = SourceView::open(&link, 80, 12).unwrap();
        view.wait_for_outline();
        let key = |code, modifiers| Event::Key(KeyEvent::new(code, modifiers));
        view.handle(key(KeyCode::Char('t'), KeyModifiers::NONE));
        view.wait_for_search_work();
        if !view.tree_only() {
            view.handle(key(KeyCode::Char('t'), KeyModifiers::NONE));
            view.wait_for_search_work();
        }
        let origin = view.tree.cursor;
        view.handle(key(KeyCode::Char('s'), KeyModifiers::CONTROL));
        view.wait_for_search_work();
        assert!(view.tree_only() && view.tree_search().is_some());
        for ch in "second".chars() {
            view.handle(key(KeyCode::Char(ch), KeyModifiers::NONE));
            view.wait_for_search_work();
        }
        assert_eq!(view.outline[view.tree.cursor].line, 3);
        view.handle(key(KeyCode::Char('g'), KeyModifiers::CONTROL));
        view.wait_for_search_work();
        assert!(view.tree_only() && view.tree_search().is_none());
        assert_eq!(view.tree.cursor, origin);
        view.handle(key(KeyCode::Char('s'), KeyModifiers::CONTROL));
        view.wait_for_search_work();
        for ch in "fn".chars() {
            view.handle(key(KeyCode::Char(ch), KeyModifiers::NONE));
            view.wait_for_search_work();
        }
        let search = |view: &SourceView| view.tree_search().unwrap().selected;
        assert_eq!(view.tree_search().unwrap().matches.len(), 2);
        let mut keymap = Keymap::document_defaults();
        keymap.set_modes(
            &crate::mode::RUST_MODE,
            &[Mode::Minibuffer, Mode::TreeSearch],
            &[],
        );
        let press_endpoint = |view: &mut SourceView, map: &mut Keymap, code, command| {
            let key = KeyEvent::new(code, KeyModifiers::NONE);
            assert_eq!(map.feed(key), Resolution::Command(command));
            view.handle(Event::Key(key));
            view.wait_for_search_work();
        };
        let query = view.tree_search().unwrap().query.clone();
        let input_cursor = view.tree_search().unwrap().input_cursor;
        press_endpoint(
            &mut view,
            &mut keymap,
            KeyCode::Home,
            Command::SelectionStart,
        );
        assert_eq!(search(&view), 0);
        press_endpoint(&mut view, &mut keymap, KeyCode::End, Command::SelectionEnd);
        assert_eq!(search(&view), 1);
        assert_eq!(view.tree_search().unwrap().query, query);
        assert_eq!(view.tree_search().unwrap().input_cursor, input_cursor);
        for (character, command, expected_cursor) in [
            ('a', Command::InputStart, 0),
            ('e', Command::InputEnd, query.chars().count()),
        ] {
            let key = KeyEvent::new(KeyCode::Char(character), KeyModifiers::CONTROL);
            assert_eq!(keymap.feed(key), Resolution::Command(command));
            view.handle(Event::Key(key));
            view.wait_for_search_work();
            assert_eq!(search(&view), 1);
            assert_eq!(view.tree_search().unwrap().input_cursor, expected_cursor);
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn source_query_word_edits_match_org_controls() {
        let mut query = "alpha beta".to_owned();
        let mut cursor = query.len();
        assert_eq!(
            edit_query(
                &mut query,
                &mut cursor,
                KeyEvent::new(KeyCode::Char('b'), KeyModifiers::ALT)
            ),
            QueryEdit::Moved
        );
        assert_eq!(&query[cursor..], "beta");
        assert_eq!(
            edit_query(
                &mut query,
                &mut cursor,
                KeyEvent::new(KeyCode::Char('d'), KeyModifiers::ALT)
            ),
            QueryEdit::Changed
        );
        assert_eq!(query, "alpha ");
        query = "one tWo".to_owned();
        cursor = 4;
        assert_eq!(
            edit_query(
                &mut query,
                &mut cursor,
                KeyEvent::new(KeyCode::Char('c'), KeyModifiers::ALT)
            ),
            QueryEdit::Changed
        );
        assert_eq!((query.as_str(), cursor), ("one Two", 7));
        assert_eq!(
            edit_query(
                &mut query,
                &mut cursor,
                KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL)
            ),
            QueryEdit::Moved
        );
        assert_eq!(cursor, 0);
        assert_eq!(
            edit_query(
                &mut query,
                &mut cursor,
                KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL)
            ),
            QueryEdit::Moved
        );
        assert_eq!(cursor, 1);
        assert_eq!(
            edit_query(
                &mut query,
                &mut cursor,
                KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL)
            ),
            QueryEdit::Changed
        );
        assert_eq!(query, "o");
    }

    #[test]
    fn unsupported_source_tree_keeps_contents_visible() {
        let path = std::env::temp_dir()
            .join(format!("ov-no-outline-{}", std::process::id()))
            .with_extension("txt");
        std::fs::write(&path, "ordinary text\n").unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: Some(1),
            search: None,
            column: None,
        };
        let mut view = SourceView::open(&link, 80, 24).unwrap();
        view.wait_for_outline();
        assert!(view.outline_ready);
        assert!(!view.handle(Event::Key(KeyEvent::new(
            KeyCode::Char('t'),
            KeyModifiers::NONE,
        ))));
        assert!(!view.tree_only());
        assert_eq!(view.echo_message(), Some("No outline for this file"));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn click_below_the_end_of_file_keeps_point_and_marks() {
        let path = std::env::temp_dir()
            .join(format!("ov-source-click-eof-{}", std::process::id()))
            .with_extension("rs");
        std::fs::write(&path, "fn a() {}\nfn b() {}\nfn c() {}\n").unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: None,
            search: None,
            column: None,
        };
        let mut view = SourceView::open(&link, 80, 12).unwrap();
        view.wait_for_outline();
        let click = |row| {
            Event::Mouse(crossterm::event::MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 4,
                row,
                modifiers: KeyModifiers::NONE,
            })
        };
        let point = view.point;
        let marks = view.marks.len();
        view.handle(click(8));
        view.wait_for_search_work();
        assert_eq!(view.point, point);
        assert_eq!(view.marks.len(), marks);
        assert!(view.point >= 1);
        // At the top of the file there is no header row: row 1 is line 2.
        view.handle(click(1));
        view.wait_for_search_work();
        assert_eq!(view.point, 2);
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn layout_transfer_keeps_wrapped_top_independent_of_point_and_observes_movement() {
        let source = format!(
            "{}\n{}",
            "αβγδ0123456789".repeat(30),
            "next line\n".repeat(40)
        );
        let (mut view, path) = open_ready("transfer-wrap", "txt", &source, None);
        view.resize(12, 12);
        view.draw(&mut Canvas::new(12, 12)).unwrap();
        // Point on a later row of the same wrapped line, shown below the top.
        view.move_point(5);
        view.top = 3;
        let column = view.editor_column();
        assert!(column > 12);
        let top = reload::capture_layout(&view);
        let super::super::state_transfer::Viewport::Source(anchor, _) = top.viewport else {
            panic!("missing wrapped top anchor");
        };
        assert!(anchor.column > 1);
        let cache = view.cache.len();
        view.resize(20, 12);
        assert_eq!(view.top, view.row_for_source_mark(anchor).unwrap());
        assert_eq!(view.cache.len(), cache);
        assert_eq!(view.editor_column(), column);
        assert!(view
            .current_line_highlight
            .frame(view.point_line(), LineContext::Normal, false)
            .background()
            .is_some());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn fundamental_wrapped_movement_marks_clicks_and_resize_keep_source_columns() {
        let source = "0123456789abcdefghij\nnext line\n";
        let (mut view, path) = open_ready("wrap-position", "txt", source, None);
        super::super::line_wrap::LineWrapOwner::configure_line_wrap(
            &mut view,
            super::super::line_wrap::Defaults {
                style: super::super::line_wrap::Style::Character,
            },
        );
        view.resize(8, 24);
        assert_eq!(view.visible.len, 5);
        // No header row: screen rows are visible rows.
        let mut first_frame = Canvas::new(8, 24);
        view.draw(&mut first_frame).unwrap();
        view.move_point(1);
        view.draw(&mut first_frame).unwrap();
        assert_eq!(
            crate::tui::current_line::cell_background(&first_frame, 1, 0),
            faces::SELECTED_LINE.bg
        );
        assert_eq!(
            crate::tui::current_line::cell_background(&first_frame, 0, 0),
            None
        );
        assert_eq!(
            (view.point, view.editor_column(), view.visible_row()),
            (1, 8, 1)
        );
        let mark = view.current_mark();
        let external = FileMark::source(&path, None, mark.clone());
        assert_eq!(external.source_mark(), mark);
        view.resize(12, 24);
        assert_eq!(
            (view.point, view.editor_column(), view.visible_row()),
            (1, 8, 0)
        );
        view.restore_external_mark(mark.clone());
        view.resize(8, 24);
        assert_eq!(view.visible_row(), 1);
        view.handle(Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 2,
            row: 2,
            modifiers: KeyModifiers::NONE,
        }));
        view.wait_for_search_work();
        assert_eq!((view.point, view.editor_column()), (1, 17));
        view.restore_external_mark(mark);
        view.draw(&mut Canvas::new(8, 24)).unwrap();
        let mut frame = Canvas::new(8, 24);
        view.draw(&mut frame).unwrap();
        // A file without symbols never shows a header (decision-header-bof).
        assert_eq!(frame.row_text(0), "0123456↩");
        assert_eq!(frame.row_text(1), "789abcd↩");
        assert_eq!(frame.row_text(2).trim_end(), "efghij");
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn wrapped_search_lands_on_the_match_and_highlights_across_a_break() {
        use crate::tui::current_line::cell_background;
        let source = "0123456789abcdefghij\nlast\n";
        let (mut view, path) = open_ready("wrap-search", "txt", source, None);
        super::super::line_wrap::LineWrapOwner::configure_line_wrap(
            &mut view,
            super::super::line_wrap::Defaults {
                style: super::super::line_wrap::Style::Character,
            },
        );
        view.resize(8, 24);
        view.start_search(false);
        view.search_mut().unwrap().query = "89abc".to_owned();
        view.refresh_search();
        view.wait_for_search_work();
        assert_eq!(
            (view.point, view.editor_column(), view.visible_row()),
            (1, 14, 1)
        );
        // A second match crosses the 7-column boundary.
        view.search_mut().unwrap().query = "6789".to_owned();
        view.refresh_search();
        view.wait_for_search_work();
        let mut frame = Canvas::new(8, 24);
        view.draw(&mut frame).unwrap();
        assert_eq!(
            cell_background(&frame, 0, 6),
            faces::SEARCH_CURRENT_MATCH.bg
        );
        assert_eq!(
            cell_background(&frame, 1, 0),
            faces::SEARCH_CURRENT_MATCH.bg
        );
        view.resize(12, 24);
        assert_eq!((view.point, view.editor_column()), (1, 11));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn continuation_and_end_markers_have_independent_live_faces() {
        let source = "    call.with_a_long_name().and_another_call().and_more();\n";
        for width in [100, 54] {
            // Force continuations at either real terminal width.
            let repeated = source.repeat(4).replace('\n', "");
            let (mut wrapped, wrapped_path) = open_ready("wrap-faces-wide", "txt", &repeated, None);
            wrapped.resize(width, 30);
            for swapped in [false, true] {
                let colours = if swapped {
                    ([34, 51, 68], [85, 102, 119])
                } else {
                    ([85, 102, 119], [34, 51, 68])
                };
                let theme = faces::Theme {
                    faces: vec![
                        (
                            faces::LINE_WRAP_CONTINUATION,
                            faces::FaceAttributes {
                                fg: Some(Some(colours.0)),
                                ..Default::default()
                            },
                        ),
                        (
                            faces::LINE_WRAP_INDICATOR,
                            faces::FaceAttributes {
                                fg: Some(Some(colours.1)),
                                ..Default::default()
                            },
                        ),
                    ],
                    ..Default::default()
                };
                faces::activate(&[&theme]);
                let mut frame = Canvas::new(width, 30);
                wrapped.draw(&mut frame).unwrap();
                let mut counts = [0, 0];
                for row in 0..30 {
                    for cell in frame.row(row) {
                        let marker = match char::from_u32(cell.glyph) {
                            Some('↪') => 0,
                            Some('↩') => 1,
                            _ => continue,
                        };
                        assert_eq!(
                            frame.palette.rgb_of(cell.fg),
                            Some(if marker == 0 { colours.0 } else { colours.1 })
                        );
                        counts[marker] += 1;
                    }
                }
                assert!(counts.iter().all(|count| *count > 0), "{counts:?}");
            }
            faces::activate(&[]);
            std::fs::remove_file(wrapped_path).unwrap();
        }
    }

    #[test]
    fn attached_windows_reuse_geometry_without_sharing_point_or_viewport() {
        let (mut original, path) = open_ready(
            "projection-sharing",
            "txt",
            &"let value = 123;\n".repeat(6000),
            None,
        );
        original.wait_until("initial projection", |view| view.projection_job.is_none());
        let mut peer = original.attached_view(80, 24);
        assert!(Arc::ptr_eq(
            &original.buffer.projections,
            &peer.buffer.projections
        ));
        assert!(
            peer.projection_job.is_none(),
            "same-width attachment is a cache hit"
        );
        peer.wait_for_first_viewport(&WorkerPermit::for_test())
            .unwrap();
        for _ in 0..9 {
            key(&mut peer, KeyCode::Down, KeyModifiers::NONE);
        }
        let point = peer.point;
        assert!(point > original.point);
        peer.resize(54, 24);
        peer.wait_until("peer projection", |view| view.projection_job.is_none());
        assert_eq!(peer.point, point);
        peer.resize(80, 24);
        assert!(
            peer.projection_job.is_none(),
            "returning to cached width is immediate"
        );
        assert_eq!(peer.point, point);
        assert_eq!(original.point, 1);
        assert_eq!(original.top, 0);
        assert_eq!(original.projection_width, 80);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn wrapped_warm_drawing_and_motion_do_not_allocate() {
        let source = "0123456789 abcdefghij ".repeat(10) + "\n";
        let (mut view, path) = open_ready("wrap-alloc", "txt", &source.repeat(40), None);
        for width in [100, 54] {
            view.resize(width, 30);
            view.wait_for_first_viewport(&WorkerPermit::for_test())
                .unwrap();
            let mut frame = Canvas::new(width, 30);
            // Prepare every line used by the warm scrolling loop.
            for line in 1..=view.total {
                view.prepare_literal_line(line);
            }
            for _ in 0..3 {
                view.draw(&mut frame).unwrap();
            }
            view.point_to_start();
            for _ in 0..8 {
                view.move_point(1);
                view.draw(&mut frame).unwrap();
            }
            view.point_to_start();
            view.draw(&mut frame).unwrap();
            let mut counts = [(0, 0); 8];
            for count in &mut counts {
                count.0 = crate::alloc_count::count_allocations(|| view.move_point(1)).1;
                count.1 =
                    crate::alloc_count::count_allocations(|| view.draw(&mut frame).unwrap()).1;
            }
            assert_eq!(counts, [(0, 0); 8], "width {width}");
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn large_wrapped_resize_adopts_only_the_latest_projection() {
        let source = "0123456789 abcdefghij ".repeat(10) + "\n";
        let (mut view, path) = open_ready("wrap-worker", "txt", &source.repeat(400), None);
        view.wait_for_first_viewport(&WorkerPermit::for_test())
            .unwrap();
        // The first viewport needs only a partial projection; let the
        // complete one land so it is cached for the resizes below.
        view.wait_until("complete projection", |view| view.projection_job.is_none());
        assert!(view.projection_window.is_none());
        use super::buffer::InteractionReadiness;
        assert!(!view.interaction_pending());
        assert!(!view.interaction_task_pending());
        // Background syntax outside the visible viewport does not delay a result.
        view.full_pending = true;
        view.pending.insert(usize::MAX);
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                assert!(!view.interaction_pending());
            }
        });
        assert_eq!(allocations, 0);
        view.pending.remove(&usize::MAX);
        view.full_pending = false;
        view.resize(54, 30);
        assert!(view.projection_job.is_some());
        // A window around the viewport is laid out while the rest reflows.
        assert!(view.projection_window.is_some());
        assert!(!view.interaction_pending());
        assert!(!view.interaction_task_pending());
        view.resize(80, 30);
        assert!(view.projection_job.is_none());
        assert_eq!(view.projection_width, 80);
        view.resize(54, 30);
        view.resize(100, 30);
        let deadline = Instant::now() + Duration::from_secs(10);
        while view.projection_job.is_some() && Instant::now() < deadline {
            view.poll();
            std::thread::yield_now();
        }
        assert!(view.projection_job.is_none());
        assert_eq!(view.projection_width, 100);
        assert_eq!(view.point, 1);
        let mut frame = Canvas::new(100, 30);
        view.draw(&mut frame).unwrap();
        assert_eq!(frame.row_text(1).chars().last(), Some('↩'));
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn a_partial_projection_keeps_point_visible_until_reflow_lands() {
        let line = "0123456789 abcdefghij ".repeat(10) + "\n";
        let (mut view, path) = open_ready("partial-reflow", "txt", &line.repeat(4000), None);
        view.wait_until("complete projection", |view| view.projection_job.is_none());
        let point_visible = |view: &SourceView| {
            let first = view.frame_layout().content_top(view.top);
            (first..first + view.viewport()).contains(&view.visible_row())
        };
        // A new width starts a complete reflow; hold it so the partial
        // projection stays in place for every check below.
        view.resize(54, 30);
        let (release, held) = mpsc::channel::<()>();
        let source = Arc::clone(&view.buffer.source);
        let raw = view.buffer.resource.bytes.clone();
        let options = view.buffer.line_wrap.options();
        view.projection_job = Some(WorkerJob::spawn_waking("held reflow", move |_| {
            held.recv().ok();
            LiteralProjection::prepare(&source, &raw, 54, true, options, None, None)
                .map(|prepared| Arc::new(prepared).into())
        }));
        for target in [3500, 4000] {
            view.go_to(target);
            let mut frame = Canvas::new(54, 30);
            view.draw(&mut frame).unwrap();
            let window = view
                .projection_window
                .clone()
                .expect("a partial projection");
            assert!(window.contains(&(target - 1)));
            assert!(window.len() < 1000, "the partial window is bounded");
            assert!(view.literal_lines.get(0).is_none());
            assert!(point_visible(&view), "line {target} is off screen");
            assert!(!buffer::StyledRows::geometry_pending(&view));
        }
        release.send(()).unwrap();
        view.wait_until("complete projection", |view| view.projection_job.is_none());
        assert!(view.projection_window.is_none());
        assert!(view.literal_lines.get(0).is_some());
        assert!(
            point_visible(&view),
            "the complete projection moved point off screen"
        );
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn completed_unpolled_recovery_cancellation_retires_the_counts_off_ui() {
        let line = "0123456789 abcdefghij ".repeat(3) + " tailtail\n";
        let (mut view, path) = open_ready("recovery-cancel", "txt", &line.repeat(40_000), None);
        view.wait_until("initial projection", |view| view.projection_job.is_none());
        view.suspend_highlighting();
        view.resize(54, 30);
        view.projection_job = Some(WorkerJob::spawn_waking("failed reflow", |_| {
            Err("forced reflow failure".to_owned())
        }));
        view.wait_until("failed projection", |view| view.projection_job.is_none());
        view.go_to(3500);
        assert!(view.project_viewport_window());
        let mut recovery = view.projection_job.take().unwrap().wait_result().unwrap();
        assert!(recovery.window.is_some());
        assert_eq!(recovery.projection.counts.len(), 40_000);
        let counts = Arc::downgrade(&recovery.projection.counts);
        assert_eq!(counts.strong_count(), 1, "uncached counts have one owner");
        let (sent, received) = std::sync::mpsc::channel();
        recovery.drop_probe = Some(projection::DropProbe(Box::new(move || {
            sent.send((thread::current().id(), counts.strong_count()))
                .unwrap();
        })));
        view.projection_job = Some(WorkerJob::spawn_waking("completed recovery", move |_| {
            Ok(recovery)
        }));
        // Retain a completed result in the production job's queue. A new
        // layout cancels it through project_rows without ordinary UI polling.
        view.projection_job.as_mut().unwrap().wait_ready();
        view.resize(80, 30);
        let (dropped_on, owners) = received.recv_timeout(Duration::from_secs(10)).unwrap();
        std::fs::remove_file(path).unwrap();
        assert_eq!(owners, 0, "the last whole-file counts owner was destroyed");
        assert_ne!(dropped_on, thread::current().id(), "counts destroyed on UI");
    }

    #[test]
    fn failed_recovery_metadata_stays_off_ui_as_offscreen_content_grows() {
        use super::buffer::StyledRows;
        let line = "0123456789 abcdefghij ".repeat(3) + " tailtail\n";
        for wrapped in [true, false] {
            let mut observations = Vec::new();
            for total in [4000, 40_000] {
                let (mut view, path) = open_ready(
                    &format!("recovery-metadata-{wrapped}-{total}"),
                    "txt",
                    &line.repeat(total),
                    None,
                );
                view.wait_until("initial projection", |view| view.projection_job.is_none());
                view.suspend_highlighting();
                if !wrapped {
                    view.buffer.line_wrap.toggle();
                }
                view.resize(54, 30);
                view.projection_job = Some(WorkerJob::spawn_waking("failed reflow", |_| {
                    Err("forced reflow failure".to_owned())
                }));
                view.wait_until("failed projection", |view| view.projection_job.is_none());
                projection::METADATA_LINES.with(|count| count.set(0));
                view.go_to(3500);
                let deadline = Instant::now() + Duration::from_secs(30);
                while !view.visible_rows_styled() || view.geometry_pending() {
                    view.poll();
                    assert!(Instant::now() < deadline, "window recovery stalled");
                    thread::yield_now();
                }
                let window = view.projection_window.clone().unwrap();
                assert!(window.contains(&3499) && window.len() < 1000);
                let visited = projection::METADATA_LINES.with(std::cell::Cell::get);
                observations.push((window, visited));
                view.draw(&mut Canvas::new(54, 30)).unwrap();
                std::fs::remove_file(path).unwrap();
            }
            assert_eq!(
                observations[0].0, observations[1].0,
                "the window must stay fixed"
            );
            assert_eq!(
                (observations[0].1, observations[1].1),
                (0, 0),
                "whole-file metadata visited on UI, wrapped={wrapped}"
            );
        }
    }

    #[test]
    fn failed_reflow_arms_recovery_with_a_complete_syntax_cache() {
        use super::buffer::{InteractionReadiness, StyledRows};
        let source = (0..4000)
            .map(|index| format!("// row_{index:04} {}\n", "word ".repeat(12)))
            .collect::<String>();
        assert!(source.len() < 512 * 1024);
        for wrapped in [true, false] {
            for width in [100, 54] {
                let (mut view, path) = open_ready(
                    &format!("failed-cached-{wrapped}-{width}"),
                    "rs",
                    &source,
                    None,
                );
                view.wait_until("complete syntax and geometry", |view| {
                    view.fully_cached && view.projection_job.is_none()
                });
                if !wrapped {
                    view.buffer.line_wrap.toggle();
                }
                view.resize(width, 30);
                assert!(view.projection_window.is_some());
                view.projection_job = Some(WorkerJob::spawn_waking("failed reflow", |_| {
                    Err("forced reflow failure".to_owned())
                }));
                view.wait_until("failed projection", |view| view.projection_job.is_none());
                view.wait_until("settled cached viewport", |view| view.optional_work() == 0);
                assert!(
                    view.fully_cached && view.partial.is_empty() && view.approximate.is_empty()
                );
                view.go_to(3500);
                let mark = view.current_mark();
                assert!(view.geometry_pending());
                assert_ne!(
                    view.optional_work(),
                    0,
                    "geometry recovery must arm independently of syntax demand"
                );
                let deadline = Instant::now() + Duration::from_secs(30);
                // Exercise the ordinary poll and pre-composition readiness gate;
                // no direct call to projection recovery can rescue this fixture.
                while !view.visible_rows_styled() || view.geometry_pending() {
                    view.poll();
                    assert!(
                        Instant::now() < deadline,
                        "cached viewport recovery stalled"
                    );
                    thread::yield_now();
                }
                assert_eq!(view.current_mark(), mark);
                assert!(!view.interaction_pending());
                assert!(view.fully_cached);
                assert!(view.projection_job.is_none());
                assert!(view.projection_covers_viewport());
                view.draw(&mut Canvas::new(width, 30)).unwrap();
                std::fs::remove_file(path).unwrap();
            }
        }
    }

    #[test]
    fn failed_reflow_rewindows_without_losing_point_or_viewport() {
        for wrapped in [true, false] {
            for width in [100, 54] {
                let line = "0123456789 abcdefghij ".repeat(12) + "\n";
                let (mut view, path) = open_ready(
                    &format!("failed-reflow-{wrapped}-{width}"),
                    "txt",
                    &line.repeat(4000),
                    None,
                );
                view.wait_until("initial projection", |view| view.projection_job.is_none());
                view.suspend_highlighting();
                if !wrapped {
                    view.buffer.line_wrap.toggle();
                }
                view.resize(width, 30);
                let original = view.projection_window.clone().expect("partial adoption");
                let (release, receive) = mpsc::channel();
                view.projection_job = Some(WorkerJob::spawn_waking("failed reflow", move |_| {
                    receive.recv().unwrap();
                    Err("forced reflow failure".to_owned())
                }));
                let point = view.current_mark();
                let top = view.top;
                release.send(()).unwrap();
                view.wait_until("failed projection", |view| view.projection_job.is_none());
                assert_eq!(view.error.as_deref(), Some("forced reflow failure"));
                assert_eq!(view.projection_window, Some(original.clone()));
                assert_eq!(view.current_mark(), point);
                assert_eq!(view.top, top);
                for target in [3500, 2000, 1] {
                    view.go_to(target);
                    let mark = view.current_mark();
                    let first = view.frame_layout().content_top(view.top);
                    let offset = view.visible_row() - first;
                    assert!(!view.projection_covers_viewport());
                    assert!(buffer::StyledRows::geometry_pending(&view));
                    view.wait_until("recovered window", |view| view.projection_covers_viewport());
                    assert_eq!(view.current_mark(), mark);
                    let first = view.frame_layout().content_top(view.top);
                    assert_eq!(view.visible_row() - first, offset);
                    let top = view.top;
                    let mut frame = Canvas::new(width, 30);
                    view.draw(&mut frame).unwrap();
                    assert_eq!(view.current_mark(), mark);
                    assert_eq!(view.top, top);
                    let window = view.projection_window.clone().expect("partial recovery");
                    assert!(window.contains(&(target - 1)));
                    assert!(
                        view.projection_job.is_none(),
                        "failed layout retried in full"
                    );
                    assert!(view.projection_covers_viewport());
                    assert!(!buffer::StyledRows::geometry_pending(&view));
                    assert!(!buffer::InteractionReadiness::interaction_pending(&view));
                    let expected = buffer::LiteralProjector::new(
                        view.projection_width,
                        view.projection_options,
                        wrapped,
                    )
                    .project_source_checked(
                        &line,
                        buffer::LiteralSource {
                            raw: &line,
                            display: &line,
                            hidden: &[],
                        },
                        || Ok(()),
                    )
                    .unwrap();
                    let actual = view.literal_lines.get(target - 1).unwrap();
                    if wrapped {
                        assert_eq!(actual.rows.len(), expected.rows.len());
                        assert!(actual.rows.len() > 1);
                        for (actual, expected) in actual.rows.iter().zip(&expected.rows) {
                            assert_eq!(
                                ov_text::strip_ansi(&actual.text),
                                ov_text::strip_ansi(&expected.text)
                            );
                        }
                    } else {
                        // Truncation stores 128-column chunks, but exposes one
                        // physical row per line to the viewport.
                        assert_eq!(actual.rows.len(), expected.rows.len());
                        let row = view.visible.row_of(target).unwrap();
                        assert_eq!(view.visible.part_at(row), 0);
                        assert_eq!(view.visible.line_at(row + 1), Some(target + 1));
                        assert!(frame.row_text(1).contains("0123456789"));
                    }
                    // Repeated polling/drawing must not restart the failed full job.
                    for _ in 0..3 {
                        view.poll();
                        view.draw(&mut frame).unwrap();
                        assert!(view.projection_job.is_none());
                    }
                }
                // An old partial window cannot cover a different wrapping policy.
                view.buffer.line_wrap.toggle();
                view.resize(width, 30);
                assert_eq!(view.projection_wrapped, !wrapped);
                assert_eq!(view.projection_width, if wrapped { 128 } else { width });
                view.projection_job = Some(WorkerJob::spawn_waking("failed reflow", |_| {
                    Err("second reflow failure".to_owned())
                }));
                view.wait_until("second failure", |view| view.projection_job.is_none());
                view.draw(&mut Canvas::new(width, 30)).unwrap();
                assert!(view.projection_covers_viewport());
                assert_eq!(view.projection_wrapped, !wrapped);
                // A genuinely new layout may prepare a complete projection again.
                if !view.buffer.line_wrap.effective() {
                    view.buffer.line_wrap.toggle();
                }
                view.resize(width + 1, 30);
                view.wait_until("new projection", |view| view.projection_job.is_none());
                assert!(!view.projection_failed);
                assert!(view.projection_window.is_none());
                std::fs::remove_file(path).unwrap();
            }
        }
    }

    #[test]
    fn failed_reflow_without_a_partial_window_stays_unready_without_retrying() {
        let line = "word ".repeat(40 * 1024) + "\n";
        let (mut view, path) = open_ready("failed-reflow-budget", "txt", &line.repeat(2), None);
        view.wait_until("initial projection", |view| view.projection_job.is_none());
        view.suspend_highlighting();
        view.resize(54, 30);
        assert!(view.projection_window.is_none());
        view.projection_job = Some(WorkerJob::spawn_waking("failed reflow", |_| {
            Err("forced reflow failure".to_owned())
        }));
        view.wait_until("failed projection", |view| view.projection_job.is_none());
        for _ in 0..3 {
            view.project_rows(54);
            view.poll();
            assert!(view.projection_job.is_none());
            assert!(buffer::StyledRows::geometry_pending(&view));
        }
        // Returning to an already complete layout clears the failed request.
        view.resize(80, 24);
        assert!(!view.projection_failed);
        assert!(view.projection_job.is_none());
        assert!(!buffer::StyledRows::geometry_pending(&view));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_partial_projection_is_bounded_in_bytes() {
        // Two lines of 200 KiB: the viewport alone exceeds the UI-thread
        // budget, so the view waits for the complete reflow instead.
        let line = "word ".repeat(40 * 1024) + "\n";
        let (mut view, path) = open_ready("partial-budget", "txt", &line.repeat(2), None);
        view.wait_until("complete projection", |view| view.projection_job.is_none());
        view.resize(54, 30);
        assert!(view.projection_job.is_some());
        assert!(view.projection_window.is_none());
        assert!(buffer::StyledRows::geometry_pending(&view));
        view.wait_until("complete projection", |view| view.projection_job.is_none());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn source_glyph_mapping_keeps_joined_and_combining_columns() {
        let raw = "a👩\u{200d}💻e\u{301}\t表x";
        for (screen, source) in [
            (0, 1),
            (1, 2),
            (2, 2),
            (3, 5),
            (4, 7),
            (7, 7),
            (8, 8),
            (9, 8),
            (10, 9),
            (11, 10),
        ] {
            assert_eq!(char_column_at(raw, &[], screen), source, "display {screen}");
        }
    }

    #[test]
    fn buried_wrapped_link_marks_restore_the_source_column() {
        let source = "# prefix prefix [[file:other.org][表表 link label]] trailing trailing\n";
        let (mut view, path) = open_ready("wrap-buried-mark", "txt", source, None);
        view.resize(12, 24);
        view.move_point(2);
        let mark = view.current_mark();
        let part = view.visible_row();
        view.suspend_highlighting();
        view.restore_external_mark(mark.clone());
        assert_eq!(view.visible_row(), part);
        assert_eq!(view.editor_column(), mark.column);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn native_source_panel_uses_presented_rows_and_targets() {
        let source = (0..40)
            .map(|i| format!("fn item{i}() {{}} // needle {i}\n"))
            .collect::<String>();
        let event = |kind, row| {
            Event::Mouse(MouseEvent {
                kind,
                row: row as u16,
                column: 3,
                modifiers: KeyModifiers::NONE,
            })
        };
        for imenu in [false, true] {
            for (old, current) in [(12, 30), (30, 12)] {
                let (mut view, path) =
                    open_ready(&format!("native-target-{imenu}-{old}"), "rs", &source, None);
                view.resize(100, old);
                if imenu {
                    key(&mut view, KeyCode::Char('t'), KeyModifiers::ALT);
                } else {
                    view.start_search(false);
                    view.search_mut().unwrap().query = "needle".into();
                    view.refresh_search();
                    view.wait_for_search_work();
                }
                let set_selected = |view: &mut SourceView, index| {
                    if imenu {
                        view.picker.as_mut().unwrap().selected = index;
                    } else {
                        view.search_mut().unwrap().selected = index;
                    }
                };
                let selected = |view: &SourceView| {
                    if imenu {
                        view.picker.as_ref().unwrap().selected
                    } else {
                        view.search().unwrap().selected
                    }
                };
                set_selected(&mut view, 20);
                let layout = view.frame_layout();
                let panel = layout.frame_panel();
                view.resize(100, current);
                for offset in [0, panel.candidates.height - 1] {
                    set_selected(&mut view, 20);
                    let first = first_visible_match(40, 20, panel.candidates.height);
                    view.handle_in(
                        event(
                            MouseEventKind::Down(MouseButton::Left),
                            panel.candidates.y + offset,
                        ),
                        Some((layout, MouseTarget::Frame(layout.frame))),
                    );
                    assert_eq!(
                        selected(&view),
                        first + offset,
                        "imenu={imenu} {old}->{current}"
                    );
                }
                for row in [
                    panel.prompt.y,
                    panel.candidates.y + panel.candidates.height,
                    layout.echo.y,
                ] {
                    set_selected(&mut view, 20);
                    let before = (view.point, view.top);
                    view.handle_in(
                        event(MouseEventKind::Down(MouseButton::Left), row),
                        Some((layout, MouseTarget::Frame(layout.frame))),
                    );
                    assert_eq!(selected(&view), 20);
                    assert_eq!((view.point, view.top), before);
                    assert!(view.pending_link.is_none());
                }
                set_selected(&mut view, 20);
                view.handle_in(
                    event(MouseEventKind::ScrollDown, panel.candidates.y),
                    Some((layout, MouseTarget::Frame(layout.frame))),
                );
                assert_eq!(selected(&view), 21);
                set_selected(&mut view, 20);
                view.handle_in(
                    event(MouseEventKind::Down(MouseButton::Left), panel.candidates.y),
                    Some((layout, MouseTarget::Window(layout.window))),
                );
                assert_eq!(selected(&view), 20);
                // An external menu miss cannot use its row budget to select native matches.
                if let Event::Mouse(mouse) = event(MouseEventKind::ScrollDown, panel.candidates.y) {
                    view.picker_wheel(mouse, layout, MouseTarget::Frame(layout.frame));
                }
                assert_eq!(selected(&view), 20);
                if imenu {
                    let mut frame = Canvas::new(100, 30);
                    view.draw_leaf(&mut frame, layout, Instant::now()).unwrap();
                    let first = first_visible_match(40, 20, panel.candidates.height);
                    let item = view.picker.as_ref().unwrap().matches[first];
                    assert!(frame
                        .row_text(layout.panel.candidates.y)
                        .contains(&view.outline[item].label));
                }
                if imenu {
                    view.picker = None;
                } else {
                    view.set_search(None);
                }
                let before = (view.point, view.top);
                view.handle_in(
                    event(MouseEventKind::Down(MouseButton::Left), panel.candidates.y),
                    Some((layout, MouseTarget::Frame(layout.frame))),
                );
                assert_eq!(
                    (view.point, view.top),
                    before,
                    "closed native state cannot body-click"
                );
                view.top = 0;
                view.handle_in(
                    event(MouseEventKind::ScrollDown, panel.candidates.y),
                    Some((layout, MouseTarget::Frame(layout.frame))),
                );
                assert_eq!(view.top, 1, "closed native state retains ordinary wheel");
                std::fs::remove_file(path).unwrap();
            }
        }
    }

    #[test]
    fn native_source_zero_rows_and_imenu_prompt_thresholds() {
        let source = (0..40)
            .map(|i| format!("fn item{i}() {{}} // needle {i}\n"))
            .collect::<String>();
        for imenu in [false, true] {
            let (mut view, path) = open_ready(&format!("native-zero-{imenu}"), "rs", &source, None);
            if imenu {
                key(&mut view, KeyCode::Char('t'), KeyModifiers::ALT);
            } else {
                view.start_search(false);
                view.search_mut().unwrap().query = "needle".into();
                view.refresh_search();
                view.wait_for_search_work();
            }
            for height in 4..=6 {
                view.resize(54, height);
                let layout = view.frame_layout();
                assert_eq!(
                    layout.panel.candidates.height,
                    if imenu { usize::from(height >= 5) } else { 0 }
                );
                assert_eq!(
                    layout.panel.prompt.height,
                    usize::from(!imenu || height >= 5)
                );
            }
            let mut layout = view.frame_layout();
            layout.panel.candidates.height = 0;
            view.resize(54, 30);
            for empty in [false, true] {
                if empty {
                    if imenu {
                        view.picker.as_mut().unwrap().matches.clear();
                    } else {
                        view.search_mut().unwrap().matches.clear();
                    }
                }
                for kind in [
                    MouseEventKind::Down(MouseButton::Left),
                    MouseEventKind::ScrollDown,
                ] {
                    let before = (view.point, view.top);
                    view.handle_in(
                        Event::Mouse(MouseEvent {
                            kind,
                            column: 3,
                            row: layout.frame_panel().candidates.y as u16,
                            modifiers: KeyModifiers::NONE,
                        }),
                        Some((layout, MouseTarget::Frame(layout.frame))),
                    );
                    assert_eq!((view.point, view.top), before);
                }
            }
            std::fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn native_source_shifted_candidate_links_and_draw_budget() {
        use super::super::window::{
            BodyMinimum, FrameId, LayoutRequest, PanelSpace, ResponsivePolicy, WindowId,
        };
        let source = (0..40)
            .map(|i| format!("fn item{i}() {{}} // needle https://example.test/{i}\n"))
            .collect::<String>();
        let (mut view, path) = open_ready("native-source-links", "rs", &source, None);
        view.resize(100, 30);
        view.start_search(false);
        view.search_mut().unwrap().query = "needle".into();
        view.refresh_search();
        view.wait_for_search_work();
        view.search_mut().unwrap().selected = 20;
        let mut request = LayoutRequest::for_screen(
            super::super::ScreenSize {
                width: 100,
                height: 30,
            },
            PanelSpace::exact(true, 2),
            BodyMinimum(0),
            true,
        );
        request.frame = FrameId(8);
        request.window = WindowId::FIRST;
        request.surface.x = 5;
        request.surface.y = 7;
        let mut layout = ResponsivePolicy::resolve(request);
        assert!(layout.rects.total.x > 5);
        let mut frame = Canvas::new(110, 40);
        view.draw_leaf(&mut frame, layout, Instant::now()).unwrap();
        let first = first_visible_match(40, 20, 2);
        let expected_line = view.search().unwrap().matches[first];
        assert!(frame
            .row_text(layout.panel.candidates.y)
            .contains(&format!("item{}", expected_line - 1)));
        let panel = layout.frame_panel();
        let candidate_links: Vec<_> = view
            .visible_links
            .iter()
            .filter(|hit| (panel.candidates.y..panel.candidates.y + 2).contains(&hit.row))
            .cloned()
            .collect();
        assert_eq!(candidate_links.len(), 2);
        let hit = &candidate_links[0];
        for kind in [
            MouseEventKind::Moved,
            MouseEventKind::Down(MouseButton::Left),
        ] {
            view.handle_in(
                Event::Mouse(MouseEvent {
                    kind,
                    column: hit.start as u16,
                    row: hit.row as u16,
                    modifiers: KeyModifiers::NONE,
                }),
                Some((layout, MouseTarget::Frame(layout.frame))),
            );
        }
        assert_eq!(view.take_pending_link().unwrap().0, hit.target);
        assert!(view.hovered_link.is_some());
        // A stale body-link cache numerically colliding with prompt/echo is ineligible.
        for row in [panel.prompt.y, layout.echo.y - 7] {
            view.visible_links.push(LinkHit {
                anchor: false,
                row,
                start: 1,
                end: 8,
                target: "https://wrong.test/body".into(),
                prepared_offset: None,
            });
            view.handle_in(
                Event::Mouse(MouseEvent {
                    kind: MouseEventKind::Down(MouseButton::Left),
                    column: 2,
                    row: row as u16,
                    modifiers: KeyModifiers::NONE,
                }),
                Some((layout, MouseTarget::Frame(layout.frame))),
            );
            assert!(view.take_pending_link().is_none());
        }
        let mut clipped = Canvas::new(110, layout.panel.candidates.y + 1);
        view.draw_leaf(&mut clipped, layout, Instant::now())
            .unwrap();
        assert_eq!(
            view.visible_links
                .iter()
                .filter(|hit| hit.row >= panel.candidates.y)
                .count(),
            1,
            "clipped second candidate produces no ghost link"
        );
        layout.panel.candidates.height = 0;
        view.draw_leaf(&mut frame, layout, Instant::now()).unwrap();
        assert!(!view
            .visible_links
            .iter()
            .any(|hit| hit.row >= panel.candidates.y));
        let point = view.point;
        view.handle_in(
            Event::Mouse(MouseEvent {
                kind: MouseEventKind::ScrollDown,
                column: 2,
                row: panel.prompt.y as u16,
                modifiers: KeyModifiers::NONE,
            }),
            Some((layout, MouseTarget::Frame(layout.frame))),
        );
        assert_eq!(
            view.point, point,
            "frame prompt does not enter bounded source fallback"
        );
        view.set_search(None);
        let layout = view.frame_layout();
        let before = view.top;
        view.handle_in(
            Event::Mouse(MouseEvent {
                kind: MouseEventKind::ScrollDown,
                column: 2,
                row: layout.echo.y as u16,
                modifiers: KeyModifiers::NONE,
            }),
            Some((layout, MouseTarget::Frame(layout.frame))),
        );
        assert!(view.top > before, "ordinary source wheel remains unbounded");
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn native_input_without_a_presented_frame_does_not_guess_geometry() {
        let source = (0..40)
            .map(|i| format!("fn item{i}() {{}} // needle {i}\n"))
            .collect::<String>();
        let (mut view, path) = open_ready("native-no-present", "rs", &source, None);
        view.resize(100, 12);
        view.wait_until("warm source rows", |view| {
            view.row_exact(1) && view.row_exact(12)
        });
        let wheel = Event::Mouse(MouseEvent {
            kind: MouseEventKind::ScrollDown,
            row: 0,
            column: 0,
            modifiers: KeyModifiers::NONE,
        });
        let before = view.top;
        view.handle_in(wheel.clone(), None);
        assert_eq!(view.top, before + 1);
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            view.handle_in(wheel.clone(), None);
        });
        assert_eq!(allocations, 0);
        view.start_search(false);
        view.search_mut().unwrap().query = "needle".into();
        view.refresh_search();
        view.wait_for_search_work();
        let before = (view.point, view.top, view.search().unwrap().selected);
        for kind in [
            MouseEventKind::ScrollDown,
            MouseEventKind::Down(MouseButton::Left),
        ] {
            view.handle_in(
                Event::Mouse(MouseEvent {
                    kind,
                    row: 6,
                    column: 3,
                    modifiers: KeyModifiers::NONE,
                }),
                None,
            );
            assert_eq!(
                (view.point, view.top, view.search().unwrap().selected),
                before
            );
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn native_source_mark_fallback_keeps_native_selection_and_wheel_policy() {
        use super::super::{
            mark_picker::{Action, MarkPicker, Ring},
            navigation::Navigation,
            window::{BodyMinimum, LayoutRequest, PanelSpace, ResponsivePolicy},
            App, ScreenSize,
        };
        let source = (0..40)
            .map(|i| format!("fn item{i}() {{}} // needle {i}\n"))
            .collect::<String>();
        let (mut view, path) = open_ready("native-mark-fallback", "rs", &source, None);
        view.resize(100, 30);
        view.start_search(false);
        view.search_mut().unwrap().query = "needle".into();
        view.refresh_search();
        view.wait_for_search_work();
        view.search_mut().unwrap().selected = 20;
        let app = App::new("* Placeholder\n", &path, 100, 30);
        let mut nav = Navigation::new(app, None, false, path.clone());
        nav.source_view = Some(view);
        let document = crate::document::OutlineDocument::org("* Placeholder\n");
        let mut picker = Box::new(MarkPicker::new(&nav, &document, Ring::Buffer));
        picker.matches.clear();
        let screen = ScreenSize {
            width: 100,
            height: 30,
        };
        let layout = ResponsivePolicy::resolve(LayoutRequest::for_screen(
            screen,
            PanelSpace::exact(true, 12),
            BodyMinimum(0),
            false,
        ));
        for (row, target, scrolls) in [
            (
                layout.frame_panel().prompt.y,
                MouseTarget::Frame(layout.frame),
                false,
            ),
            (
                layout.frame_panel().candidates.y,
                MouseTarget::Frame(layout.frame),
                false,
            ),
            (
                layout
                    .mouse_body(MouseTarget::Window(layout.window))
                    .unwrap()
                    .y,
                MouseTarget::Window(layout.window),
                true,
            ),
        ] {
            nav.source_view.as_mut().unwrap().top = 0;
            picker = match picker.handle_in(
                Event::Mouse(MouseEvent {
                    kind: MouseEventKind::ScrollDown,
                    row: row as u16,
                    column: 3,
                    modifiers: KeyModifiers::NONE,
                }),
                &mut nav,
                screen,
                layout,
                Some(target),
            ) {
                Action::Keep(picker) => picker,
                _ => panic!("wheel keeps picker"),
            };
            let view = nav.source_view.as_ref().unwrap();
            assert_eq!(view.search().unwrap().selected, 20);
            assert_eq!(view.top, usize::from(scrolls));
        }
        let view = nav.source_view.as_mut().unwrap();
        view.set_search(None);
        view.top = 0;
        picker.handle_in(
            Event::Mouse(MouseEvent {
                kind: MouseEventKind::ScrollDown,
                row: layout.frame_panel().prompt.y as u16,
                column: 3,
                modifiers: KeyModifiers::NONE,
            }),
            &mut nav,
            screen,
            layout,
            Some(MouseTarget::Frame(layout.frame)),
        );
        assert_eq!(nav.source_view.as_ref().unwrap().top, 1);
        let view = nav.source_view.as_mut().unwrap();
        view.set_tree_only(true);
        let before = view.tree.top;
        view.handle_in(
            Event::Mouse(MouseEvent {
                kind: MouseEventKind::ScrollDown,
                row: layout.frame_panel().prompt.y as u16,
                column: 3,
                modifiers: KeyModifiers::NONE,
            }),
            Some((layout, MouseTarget::Frame(layout.frame))),
        );
        assert_eq!(view.tree.top, before + 1);
        view.start_tree_search(false);
        view.tree_search_mut().unwrap().query = "item".into();
        view.refresh_tree_search();
        let selected = view.tree_search().unwrap().selected;
        view.handle_in(
            Event::Mouse(MouseEvent {
                kind: MouseEventKind::ScrollDown,
                row: layout.frame_panel().prompt.y as u16,
                column: 3,
                modifiers: KeyModifiers::NONE,
            }),
            Some((layout, MouseTarget::Frame(layout.frame))),
        );
        assert_eq!(
            view.tree_search().unwrap().selected,
            selected + 1,
            "source tree wheel retains search stepping"
        );
        std::fs::remove_file(path).unwrap();
    }
}

#[cfg(test)]
mod preparation_diagnostic_tests {
    use super::*;
    #[test]
    fn literal_preparation_diagnostics_belong_to_shared_source_interpretation() {
        let path = PathBuf::from("/immutable/source-diagnostics.rs");
        let link = FileLink {
            path: path.clone(),
            revision: Some("snapshot".into()),
            line: None,
            search: None,
            column: None,
        };
        let resource = crate::resource::ResourceData::new(
            b"fn example() {}\n".to_vec(),
            link.revision.clone(),
        );
        let diagnostics: crate::mode::runtime::Diagnostics =
            vec!["Literal preparation warning".into()].into();
        let view = SourceView::from_prepared_resource(
            &link,
            &crate::mode::RUST_MODE,
            (100, 30),
            resource,
            crate::mode::RUST_MODE.create_runtime(&path),
            diagnostics.clone(),
        )
        .unwrap();
        let peer = view.attached_view(54, 30);
        assert_eq!(
            peer.buffer.diagnostics.claim().unwrap(),
            ["Literal preparation warning"]
        );
        assert!(view.buffer.diagnostics.claim().is_none());
        assert!(diagnostics.claim().is_none());
    }
}
