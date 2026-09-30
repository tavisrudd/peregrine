use super::async_open::{spawn_named, WorkerPermit};
mod highlight;
mod typed_syntax;
use super::canvas::{self, Canvas, Patch, Style};
use super::faces::{self, FaceSpec};
use super::header_line::{HeaderAnchor, HeaderLine, HeaderOutline, WithHeader};
use super::keymap::typed_char;
use super::search_ui::{
    contains_rotated_match, draw_line_result, draw_prompt, draw_result, line_indicator,
    match_patch, rebase_line_matches, rotate_line_matches, selection_counter,
    selection_key_direction, selection_key_wrap, switch_line_match_direction, wheel_direction,
    PanelRows, SearchSelection,
};
use super::{buffer, preview::PreviewOptions};
use super::{
    change_next_word_case, char_to_byte, complete_search_word, first_visible_match, half_page,
    initial_search_selection, line_search_result_rows, load_buffer_text, next_word_end,
    previous_char_boundary, previous_word_start, query_ranges, search_line_in_bytes, search_prompt,
    strip_ansi, CurrentLineHighlight, FileLink, FileMark, HeadingMatcher, LineContext, LinkHit,
    WordCase, SEARCH_PROMPT_STYLE,
};
use crate::mode::{mode_for, MajorMode};
use crate::source_outline::{self, Symbol};
use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use regex::bytes::RegexBuilder;
use std::{
    collections::{HashMap, HashSet},
    fs, io,
    path::{Path, PathBuf},
    sync::{mpsc, Arc},
    thread,
    time::{Duration, Instant},
};
use typed_syntax::{SyntaxChunk, SyntaxRow};
use unicode_width::UnicodeWidthChar;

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
}

impl VisibleLines {
    fn rebuild(
        total: usize,
        outline: &[Symbol],
        folded: &HashSet<usize>,
        zoom: Option<usize>,
    ) -> Self {
        let (start, end) = zoom
            .and_then(|index| outline.get(index))
            .map_or((1, total), |symbol| {
                (symbol.line, symbol.end_line.min(total))
            });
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

    fn line_at(&self, row: usize) -> Option<usize> {
        let index = self
            .spans
            .partition_point(|span| span.first <= row)
            .checked_sub(1)?;
        let span = self.spans[index];
        (row < span.first + span.end - span.start + 1).then_some(span.start + row - span.first)
    }

    fn row_of(&self, line: usize) -> Option<usize> {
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
struct FoldLayout {
    folded: HashSet<usize>,
    zoom: Option<usize>,
}

struct SymbolPicker {
    query: String,
    input_cursor: usize,
    matches: Vec<usize>,
    selected: usize,
    origin: SourceMark,
    layout: FoldLayout,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct SourceMark {
    pub(super) line: usize,
    pub(super) screen_offset: usize,
}

struct SourceMarkPicker {
    query: String,
    input_cursor: usize,
    matches: Vec<usize>,
    selected: usize,
    origin: SourceMark,
    layout: FoldLayout,
}

struct SourceSearch {
    query: String,
    input_cursor: usize,
    matches: Vec<usize>,
    selected: usize,
    wrap_start: usize,
    origin: SourceMark,
    layout: FoldLayout,
    anchor_line: usize,
    reverse: bool,
}

impl SourceSearch {
    fn rebase_if_wrapped(&mut self) {
        if self.matches.is_empty() || self.selected < self.wrap_start {
            return;
        }
        self.anchor_line = self.matches[self.selected];
        (self.selected, self.wrap_start) = rebase_line_matches(
            &mut self.matches,
            self.selected,
            self.wrap_start,
            self.reverse,
        );
    }
}

struct SourceTreeSearch {
    query: String,
    input_cursor: usize,
    matches: Vec<usize>,
    selected: usize,
    origin_selected: usize,
    origin_top: usize,
    reverse: bool,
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

impl SearchSelection for SourceMarkPicker {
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
        self.matches.len()
    }
    fn selected_index(&self) -> usize {
        self.selected
    }
    fn select_index(&mut self, index: usize) {
        self.selected = index;
    }
}

impl SearchSelection for SourceTreeSearch {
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum QueryEdit {
    Changed,
    Moved,
    Ignored,
}

/// The Org link face used for links inside source comments.
const COMMENT_LINK_STYLE: &str = "\x1b[1;4;38;2;81;175;239m";

/// Advance a display column over one character, expanding tabs to the same
/// eight-column stops the canvas uses.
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

fn advance_column(column: usize, ch: char) -> usize {
    if ch == '\t' {
        column + 8 - column % 8
    } else {
        column + ch.width().unwrap_or(0)
    }
}

/// The 1-based character column of `line` drawn at display column `screen`
/// (0-based), with tabs expanded as the view draws them. A click past the end
/// of the line lands just after its last character.
fn char_column_at(line: &str, screen: usize) -> usize {
    let mut column = 0;
    let mut count = 0;
    for ch in line.trim_end_matches(['\r', '\n']).chars() {
        let next = advance_column(column, ch);
        if screen < next {
            return count + 1;
        }
        column = next;
        count += 1;
    }
    count + 1
}

/// Byte offset where a comment starts on a source line, if it has one. Only
/// the common line and block comment leaders are recognised; `//` directly
/// after `:` is a URL scheme, not a comment.
fn comment_start(raw: &str) -> Option<usize> {
    let indent = raw.len() - raw.trim_start().len();
    let trimmed = &raw[indent..];
    if trimmed.starts_with('#') || trimmed.starts_with("/*") || trimmed.starts_with('*') {
        return Some(indent);
    }
    let mut from = 0;
    while let Some(relative) = raw[from..].find("//") {
        let start = from + relative;
        if !raw[..start].ends_with(':') {
            return Some(start);
        }
        from = start + 2;
    }
    None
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

/// Links inside the comment part of one source line, as display column
/// ranges of the literal text: Org bracket links (`[[…]]`) and bare
/// `http(s)://` URLs. Columns start at `origin`, so tab stops match the row
/// the line is drawn in. The line itself is never rewritten: the view
/// styles these ranges in place.
fn comment_link_spans(raw: &str, origin: usize) -> Vec<LinkHit> {
    let raw = raw.trim_end_matches(['\r', '\n']);
    let mut hits = Vec::new();
    let Some(comment) = comment_start(raw) else {
        return hits;
    };
    let mut cursor = comment;
    let mut column = origin;
    let mut column_at = 0;
    let mut brackets = true;
    loop {
        let bracket = brackets.then(|| raw[cursor..].find("[[")).flatten();
        let bare = next_bare_url(raw, cursor);
        let (start, end, target) = match (bracket.map(|at| cursor + at), bare) {
            (Some(open), bare) if bare.is_none_or(|(url, _)| open < url) => {
                let Some(close) = crate::render::org_link_close(&raw[open + 2..]) else {
                    brackets = false;
                    continue;
                };
                let end = open + 2 + close + 2;
                let link = &raw[open + 2..end - 2];
                let target = link.split_once("][").map_or(link, |(target, _)| target);
                (open, end, target)
            }
            (_, Some((start, end))) => (start, end, &raw[start..end]),
            _ => break,
        };
        cursor = end;
        if target.trim().is_empty() {
            continue;
        }
        for ch in raw[column_at..start].chars() {
            column = advance_column(column, ch);
        }
        let first = column;
        for ch in raw[start..end].chars() {
            column = advance_column(column, ch);
        }
        column_at = end;
        hits.push(LinkHit {
            row: 0,
            start: first,
            end: column,
            target: target.to_owned(),
        });
    }
    hits
}

/// Paint `spans` (display columns from `origin`) of an ANSI row in the link
/// face, keeping every other cell and escape exactly as highlighted.
fn style_link_columns(text: &str, spans: &[LinkHit], origin: usize) -> String {
    if spans.is_empty() {
        return text.to_owned();
    }
    let mut output = String::with_capacity(text.len() + spans.len() * 48);
    let mut state = String::new();
    let mut column = origin;
    let mut span = 0;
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
            if sequence == "\x1b[0m" || sequence == "\x1b[m" {
                state.clear();
            } else {
                state.push_str(sequence);
            }
            if !inside {
                output.push_str(sequence);
            }
            continue;
        }
        if inside && column >= spans[span].end {
            output.push_str("\x1b[0m");
            output.push_str(&state);
            inside = false;
            span += 1;
        }
        if !inside && spans.get(span).is_some_and(|hit| column >= hit.start) {
            output.push_str(COMMENT_LINK_STYLE);
            inside = true;
        }
        output.push(ch);
        column = advance_column(column, ch);
    }
    if inside {
        output.push_str("\x1b[0m");
        output.push_str(&state);
    }
    output
}

pub(super) fn edit_query(query: &mut String, cursor: &mut usize, key: KeyEvent) -> QueryEdit {
    let mut modifiers = key.modifiers;
    if modifiers.contains(KeyModifiers::META) {
        modifiers.remove(KeyModifiers::META);
        modifiers.insert(KeyModifiers::ALT);
    }
    match (modifiers, key.code) {
        (_, KeyCode::Backspace) => {
            let start = previous_char_boundary(query, *cursor);
            if start == *cursor {
                return QueryEdit::Ignored;
            }
            query.replace_range(start..*cursor, "");
            *cursor = start;
            QueryEdit::Changed
        }
        (KeyModifiers::NONE, KeyCode::Delete) => {
            if *cursor == query.len() {
                return QueryEdit::Ignored;
            }
            let end = query[*cursor..]
                .char_indices()
                .nth(1)
                .map_or(query.len(), |(index, _)| *cursor + index);
            query.replace_range(*cursor..end, "");
            QueryEdit::Changed
        }
        (KeyModifiers::NONE, KeyCode::Left) => {
            *cursor = previous_char_boundary(query, *cursor);
            QueryEdit::Moved
        }
        (KeyModifiers::NONE, KeyCode::Right) => {
            *cursor = query[*cursor..]
                .char_indices()
                .nth(1)
                .map_or(query.len(), |(index, _)| *cursor + index);
            QueryEdit::Moved
        }
        (KeyModifiers::CONTROL, KeyCode::Char('a')) => {
            *cursor = 0;
            QueryEdit::Moved
        }
        (KeyModifiers::CONTROL, KeyCode::Char('e')) => {
            *cursor = query.len();
            QueryEdit::Moved
        }
        (KeyModifiers::CONTROL, KeyCode::Char('b')) => {
            *cursor = previous_char_boundary(query, *cursor);
            QueryEdit::Moved
        }
        (KeyModifiers::CONTROL, KeyCode::Char('f')) => {
            *cursor = query[*cursor..]
                .char_indices()
                .nth(1)
                .map_or(query.len(), |(index, _)| *cursor + index);
            QueryEdit::Moved
        }
        (KeyModifiers::CONTROL, KeyCode::Char('k')) => {
            if *cursor == query.len() {
                return QueryEdit::Ignored;
            }
            query.truncate(*cursor);
            QueryEdit::Changed
        }
        (KeyModifiers::CONTROL, KeyCode::Char('u')) => {
            if query.is_empty() {
                return QueryEdit::Ignored;
            }
            query.clear();
            *cursor = 0;
            QueryEdit::Changed
        }
        (KeyModifiers::CONTROL, KeyCode::Char('w')) => {
            let start = char_to_byte(
                query,
                previous_word_start(query, query[..*cursor].chars().count()),
            );
            if start == *cursor {
                return QueryEdit::Ignored;
            }
            query.replace_range(start..*cursor, "");
            *cursor = start;
            QueryEdit::Changed
        }
        (KeyModifiers::ALT, KeyCode::Char('b')) => {
            *cursor = char_to_byte(
                query,
                previous_word_start(query, query[..*cursor].chars().count()),
            );
            QueryEdit::Moved
        }
        (KeyModifiers::ALT, KeyCode::Char('f')) => {
            *cursor = char_to_byte(
                query,
                next_word_end(query, query[..*cursor].chars().count()),
            );
            QueryEdit::Moved
        }
        (KeyModifiers::ALT, KeyCode::Char('d')) => {
            let end = char_to_byte(
                query,
                next_word_end(query, query[..*cursor].chars().count()),
            );
            if end == *cursor {
                return QueryEdit::Ignored;
            }
            query.replace_range(*cursor..end, "");
            QueryEdit::Changed
        }
        (KeyModifiers::ALT, KeyCode::Char('c' | 'l' | 'u')) => {
            let case = match key.code {
                KeyCode::Char('c') => WordCase::Capitalize,
                KeyCode::Char('l') => WordCase::Lower,
                _ => WordCase::Upper,
            };
            let Some(chars) = change_next_word_case(query, query[..*cursor].chars().count(), case)
            else {
                return QueryEdit::Ignored;
            };
            *cursor = char_to_byte(query, chars);
            QueryEdit::Changed
        }
        (KeyModifiers::NONE | KeyModifiers::SHIFT, KeyCode::Char(_)) => {
            let ch = typed_char(key).unwrap();
            query.insert(*cursor, ch);
            *cursor += ch.len_utf8();
            QueryEdit::Changed
        }
        _ => QueryEdit::Ignored,
    }
}

struct Request {
    /// Chunks the view needs, most urgent first. A newer request replaces
    /// the worker's queue.
    chunks: Vec<usize>,
}

enum HighlightResult {
    /// Rows depend only on the source, never on the request that asked for
    /// them, so the view keeps every chunk it receives.
    Chunk {
        chunk: usize,
        rows: Result<Vec<String>, String>,
        typed: Option<SyntaxChunk>,
    },
    FullComplete(Result<(), String>),
}

/// Whether a file gets the whole-file syntax pass: a file of at most 512
/// KiB with more than one chunk, in a mode that asks for the pass.
fn full_cache_eligible(mode: &'static MajorMode, bytes: usize, lines: usize) -> bool {
    mode.highlight().full_pass() && bytes <= 512 * 1024 && lines > CHUNK
}

/// What the highlight worker needs to know about one file.
#[derive(Clone)]
struct WorkerSetup {
    source: Arc<Vec<u8>>,
    path: PathBuf,
    total: usize,
    delta_rows: Option<Arc<Vec<String>>>,
    full_eligible: bool,
    typed_eligible: bool,
    /// The bat syntax the mode names, if bat should not pick it from the
    /// path.
    syntax: Option<&'static str>,
}

/// The background highlight loop. Assets load once; syntect state is kept
/// at every chunk boundary the parse has passed, so a chunk costs its own
/// lines plus any lines between the furthest parsed point and it. New
/// requests are read between chunks. With `full_eligible`, idle time walks
/// the rest of the file and reports completion.
/// Start the highlight worker thread. It holds `token` until it exits.
fn spawn_highlight_worker(
    setup: WorkerSetup,
    requests: mpsc::Receiver<Request>,
    results: mpsc::Sender<HighlightResult>,
    token: Arc<()>,
) -> io::Result<()> {
    thread::Builder::new()
        .name("ov-highlight-source".to_owned())
        .spawn(move || {
            let _token = token;
            highlight_worker(setup, requests, results);
        })
        .map(drop)
}

fn highlight_worker(
    setup: WorkerSetup,
    requests: mpsc::Receiver<Request>,
    results: mpsc::Sender<HighlightResult>,
) {
    let WorkerSetup {
        source,
        path,
        total,
        delta_rows,
        full_eligible,
        typed_eligible,
        syntax,
    } = setup;
    let chunk_count = total.div_ceil(CHUNK);
    if let Some(rows) = delta_rows {
        while let Ok(mut request) = requests.recv() {
            while let Ok(newer) = requests.try_recv() {
                request = newer;
            }
            for chunk in request.chunks {
                let rows = rows
                    .iter()
                    .skip(chunk * CHUNK)
                    .take(CHUNK)
                    .cloned()
                    .collect();
                let message = HighlightResult::Chunk {
                    chunk,
                    rows: Ok(rows),
                    typed: None,
                };
                if results.send(message).is_err() {
                    return;
                }
            }
        }
        return;
    }
    let assets = std::panic::catch_unwind(highlight::Assets::load)
        .map_err(|_| "Syntax highlighting failed; showing plain text".to_owned());
    let mut highlighter = match &assets {
        Ok(assets) => std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            assets.highlighter(&source, &path, syntax)
        }))
        .unwrap_or_else(|_| Err("Syntax highlighting failed; showing plain text".to_owned())),
        Err(error) => Err(error.clone()),
    };
    let mut broken = highlighter.as_ref().err().cloned();
    let mut queue: Vec<usize> = Vec::new();
    // Next chunk the full pass emits; `chunk_count` once it has finished.
    let mut full_next = if full_eligible { 0 } else { chunk_count };
    let mut full_reported = !full_eligible;
    loop {
        let message = if queue.is_empty() && full_reported {
            match requests.recv() {
                Ok(message) => Some(message),
                Err(_) => return,
            }
        } else {
            match requests.try_recv() {
                Ok(message) => Some(message),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(mpsc::TryRecvError::Disconnected) => return,
            }
        };
        if let Some(mut request) = message {
            while let Ok(newer) = requests.try_recv() {
                request = newer;
            }
            queue = request.chunks;
            queue.retain(|chunk| *chunk < chunk_count);
            queue.reverse();
            continue;
        }
        let Ok(active) = &mut highlighter else {
            // No highlighter: answer every request with an error so the view
            // falls back to plain rows, and report the full pass as failed.
            let error = broken.clone().unwrap_or_default();
            for chunk in queue.drain(..).rev() {
                let message = HighlightResult::Chunk {
                    chunk,
                    rows: Err(error.clone()),
                    typed: None,
                };
                if results.send(message).is_err() {
                    return;
                }
            }
            if !full_reported {
                full_reported = true;
                let _ = results.send(HighlightResult::FullComplete(Err(error)));
            }
            continue;
        };
        // One unit of work: a queued chunk that starts at a checkpoint, else
        // one chunk of progress toward the nearest queued chunk, else one
        // chunk of the full pass.
        let reachable = active.reachable();
        let (chunk, emit, from_queue) =
            if let Some(position) = queue.iter().rposition(|chunk| *chunk < reachable) {
                (queue.remove(position), true, true)
            } else if !queue.is_empty() {
                (
                    reachable - 1,
                    full_eligible && full_next == reachable - 1,
                    false,
                )
            } else if full_next < chunk_count {
                (full_next.min(reachable - 1), true, false)
            } else {
                if !full_reported {
                    full_reported = true;
                    let result = match &broken {
                        Some(error) => Err(error.clone()),
                        None => Ok(()),
                    };
                    if results.send(HighlightResult::FullComplete(result)).is_err() {
                        return;
                    }
                }
                continue;
            };
        let outcome = if let Some(error) = &broken {
            Err(error.clone())
        } else {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                active.highlight(chunk, emit, typed_eligible)
            }))
            .unwrap_or_else(|_| Err("Syntax highlighting failed; showing plain text".to_owned()))
        };
        if full_next == chunk && emit {
            full_next += 1;
        }
        let message = match outcome {
            Ok(Some(highlighted)) => HighlightResult::Chunk {
                chunk,
                rows: Ok(highlighted.rows),
                typed: highlighted.typed,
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
                            chunk: waiting,
                            rows: Err(error.clone()),
                            typed: None,
                        };
                        if results.send(message).is_err() {
                            return;
                        }
                    }
                    full_next = chunk_count;
                    if !emit {
                        continue;
                    }
                }
                HighlightResult::Chunk {
                    chunk,
                    rows: Err(error),
                    typed: None,
                }
            }
        };
        if results.send(message).is_err() {
            return;
        }
    }
}

struct PreparedOutline {
    symbols: Vec<Symbol>,
    parents: Vec<usize>,
    at_line: Vec<usize>,
}

fn prepare_outline(symbols: Vec<Symbol>, total: usize) -> PreparedOutline {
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
        symbols,
        parents,
        at_line,
    }
}

/// What a source window shows and where its keys go; the states exclude
/// each other.
enum SourceMode {
    Source,
    /// Incremental search in the source.
    Search(SourceSearch),
    /// The symbol tree, with its own symbol search.
    Tree(Option<SourceTreeSearch>),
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

pub(super) struct SourceView {
    /// The buffer's major mode.
    pub(super) major_mode: &'static MajorMode,
    path: PathBuf,
    path_label: String,
    modified_label: Option<String>,
    /// The file's modification time when this view read it.
    modified: Option<std::time::SystemTime>,
    revision: Option<String>,
    pub(super) total: usize,
    top: usize,
    point: usize,
    current_line_highlight: CurrentLineHighlight,
    point_column: Option<(usize, usize)>,
    width: usize,
    pub(super) height: usize,
    source: Arc<Vec<u8>>,
    line_starts: Vec<usize>,
    link_lines: HashSet<usize>,
    marks: Vec<SourceMark>,
    link_landing: Option<SourceMark>,
    link_flash: Option<super::LinkPulse>,
    landing_target: Option<String>,
    mark_picker: Option<SourceMarkPicker>,
    external_picker_rows: Option<usize>,
    /// Source, incremental search or the symbol tree: one mode at a time.
    mode: SourceMode,
    cache: HashMap<usize, Vec<String>>,
    typed_cache: HashMap<usize, SyntaxChunk>,
    pending: HashSet<usize>,
    request: mpsc::Sender<Request>,
    result: mpsc::Receiver<HighlightResult>,
    /// What a highlight worker needs, kept to start a new one when a buried
    /// view is shown again.
    worker_setup: Box<WorkerSetup>,
    /// A highlight worker is running for this view.
    highlighting: bool,
    /// Held by the running worker too, so tests can count live workers.
    worker_token: Arc<()>,
    error: Option<String>,
    /// The last poll stopped at its result limit with results still queued.
    results_backlog: bool,
    /// Read by the scroll harness to pick its warm runs.
    #[cfg(test)]
    full_eligible: bool,
    full_pending: bool,
    fully_cached: bool,
    outline: Vec<Symbol>,
    outline_parents: Vec<usize>,
    outline_at_line: Vec<usize>,
    outline_result: mpsc::Receiver<PreparedOutline>,
    outline_ready: bool,
    folded: HashSet<usize>,
    fold_markers: HashSet<usize>,
    zoom: Option<usize>,
    visible: VisibleLines,
    picker: Option<SymbolPicker>,
    tree_selected: usize,
    tree_top: usize,
    last_tree_click: Option<(Instant, usize)>,
    recenter_step: u8,
    /// The window's header line over this buffer's symbol outline.
    pub(super) header: HeaderLine,
    comment_links: HashMap<usize, Vec<LinkHit>>,
    visible_links: Vec<LinkHit>,
    hovered_link: Option<(usize, usize, usize)>,
    pending_link: Option<(String, bool)>,
    echo_message: Option<String>,
}

impl WithHeader for SourceView {
    fn header_line(&mut self) -> &mut HeaderLine {
        &mut self.header
    }
}

/// A source file's symbol outline for its header: the innermost symbol
/// enclosing point (or the tree's selection) and its ancestors.
impl HeaderOutline for SourceView {
    fn header_entry(&self, _anchor: HeaderAnchor) -> Option<usize> {
        if self.tree_only() {
            self.outline
                .get(self.tree_selected)
                .map(|_| self.tree_selected)
        } else {
            self.current_symbol_index()
        }
    }

    fn outline_parent(&self, entry: usize) -> Option<usize> {
        self.outline_parents
            .get(entry)
            .copied()
            .filter(|parent| *parent != usize::MAX)
    }

    fn entry_on_screen(&self, entry: usize) -> bool {
        if self.tree_only() {
            (self.tree_top..self.tree_top + self.tree_rows()).contains(&entry)
        } else {
            self.visible
                .row_of(self.outline[entry].line)
                .is_some_and(|row| row >= self.top && row < self.top + self.viewport())
        }
    }

    fn entry_segment(&self, entry: usize, label: &mut String) -> (usize, usize) {
        let symbol = &self.outline[entry];
        label.push_str(&symbol.label);
        (symbol.line, symbol.depth + 1)
    }

    fn header_may_hold(&self) -> bool {
        !self.tree_only()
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
        match search {
            Some(search) => {
                debug_assert!(matches!(
                    self.mode,
                    SourceMode::Source | SourceMode::Search(_)
                ));
                self.mode = SourceMode::Search(search);
            }
            None => {
                if matches!(self.mode, SourceMode::Search(_)) {
                    self.mode = SourceMode::Source;
                }
            }
        }
    }

    fn take_search(&mut self) -> Option<SourceSearch> {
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
        matches!(self.mode, SourceMode::Tree(_))
    }

    /// Shows the symbol tree, or with `false` returns to the source and
    /// drops any symbol search in the tree.
    fn set_tree_only(&mut self, tree: bool) {
        if tree {
            if !self.tree_only() {
                debug_assert!(matches!(self.mode, SourceMode::Source));
                self.mode = SourceMode::Tree(None);
            }
        } else if self.tree_only() {
            self.mode = SourceMode::Source;
        }
    }

    fn tree_search(&self) -> Option<&SourceTreeSearch> {
        match &self.mode {
            SourceMode::Tree(search) => search.as_ref(),
            _ => None,
        }
    }

    fn tree_search_mut(&mut self) -> Option<&mut SourceTreeSearch> {
        match &mut self.mode {
            SourceMode::Tree(search) => search.as_mut(),
            _ => None,
        }
    }

    /// Starts or ends a symbol search in the tree; outside the tree there is
    /// none to set.
    fn set_tree_search(&mut self, search: Option<SourceTreeSearch>) {
        if let SourceMode::Tree(current) = &mut self.mode {
            *current = search;
        } else {
            debug_assert!(search.is_none(), "a tree search needs the tree");
        }
    }

    fn take_tree_search(&mut self) -> Option<SourceTreeSearch> {
        match &mut self.mode {
            SourceMode::Tree(search) => search.take(),
            _ => None,
        }
    }

    pub(super) fn mark_key(&self) -> (PathBuf, Option<String>) {
        (self.path.clone(), self.revision.clone())
    }

    /// The file's modification time when this view read it.
    pub(super) fn modified(&self) -> Option<std::time::SystemTime> {
        self.modified
    }

    /// Stop highlighting while the view is buried: the worker's request
    /// channel closes, so it exits and frees its syntax assets, and the
    /// highlighted rows go. [`Self::resume_highlighting`] starts again.
    pub(super) fn suspend_highlighting(&mut self) {
        // Replacing both ends drops this view's sender and receiver.
        self.request = mpsc::channel().0;
        self.result = mpsc::channel().1;
        self.highlighting = false;
        self.cache = HashMap::new();
        self.typed_cache = HashMap::new();
        self.pending = HashSet::new();
        self.comment_links = HashMap::new();
        self.results_backlog = false;
        self.full_pending = false;
        self.fully_cached = false;
    }

    /// Start a highlight worker for a view shown again, and request the
    /// rows on screen. Returns whether a worker is running.
    pub(super) fn resume_highlighting(&mut self) -> bool {
        if self.highlighting {
            return true;
        }
        let (request_tx, request_rx) = mpsc::channel::<Request>();
        let (result_tx, result_rx) = mpsc::channel::<HighlightResult>();
        match spawn_highlight_worker(
            (*self.worker_setup).clone(),
            request_rx,
            result_tx,
            Arc::clone(&self.worker_token),
        ) {
            Ok(()) => {
                self.request = request_tx;
                self.result = result_rx;
                self.highlighting = true;
                self.full_pending = self.worker_setup.full_eligible;
            }
            Err(error) => self.error = Some(format!("Syntax highlighting did not start: {error}")),
        }
        // Rows requested while buried went nowhere.
        self.pending.clear();
        self.request_visible();
        self.highlighting
    }

    /// A handle whose strong count is the number of holders alive: this
    /// view and its running highlight worker.
    #[cfg(test)]
    pub(super) fn highlight_worker_token(&self) -> std::sync::Weak<()> {
        Arc::downgrade(&self.worker_token)
    }

    /// `g m`: open the picker over this file's own marks, the ones set
    /// since the view was shown. `false` when the file has none.
    pub(super) fn open_file_mark_picker(&mut self) -> bool {
        if self.marks.is_empty() {
            return false;
        }
        self.mark_picker = Some(SourceMarkPicker {
            query: String::new(),
            input_cursor: 0,
            matches: Vec::new(),
            selected: 0,
            origin: self.current_mark(),
            layout: self.fold_layout(),
        });
        self.current_line_highlight.in_picker = PreviewOptions::FILE_MARKS.current_line;
        self.refresh_mark_picker();
        true
    }

    /// A picker previews locations in this view: an outside one (`x f`,
    /// `x b`, `r`) or its own mark picker (`g m`).
    pub(super) fn previewing(&self) -> bool {
        self.external_picker_rows.is_some() || self.mark_picker.is_some()
    }

    pub(super) fn accepts_global_mark_keys(&self) -> bool {
        self.search().is_none()
            && self.picker.is_none()
            && self.tree_search().is_none()
            && self.mark_picker.is_none()
    }

    pub(super) fn input_mode(&self) -> Option<super::keymap::Mode> {
        use super::keymap::Mode;
        if self.mark_picker.is_some() {
            Some(Mode::MarkSearch)
        } else if self.picker.is_some() {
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

    pub(super) fn tree_unavailable_message(&self) -> Option<&'static str> {
        if !self.outline_ready {
            Some("Outline is still loading")
        } else if self.outline.is_empty() {
            Some("No outline for this file")
        } else {
            None
        }
    }

    pub(super) fn take_marks(&mut self) -> Vec<SourceMark> {
        std::mem::take(&mut self.marks)
    }

    #[cfg(test)]
    pub(super) fn restore_marks(&mut self, marks: Vec<SourceMark>) {
        self.marks = marks;
    }

    /// Point, top line, folds and zoom, for tests that check a view comes
    /// back as it was left.
    #[cfg(test)]
    pub(super) fn view_state(&self) -> (usize, usize, Vec<usize>, Option<usize>) {
        let mut folded: Vec<_> = self.folded.iter().copied().collect();
        folded.sort_unstable();
        (self.point, self.top, folded, self.zoom)
    }

    #[cfg(test)]
    pub(super) fn wait_for_outline(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !self.outline_ready && Instant::now() < deadline {
            self.poll();
            std::thread::yield_now();
        }
        assert!(self.outline_ready, "source outline did not load");
    }

    /// Open `link` in the major mode the loader picks for it.
    pub(super) fn open(link: &FileLink, width: usize, height: usize) -> io::Result<Self> {
        Self::open_in_mode(link, mode_for(&link.path), width, height)
    }

    /// Open `link` as a buffer in `major_mode`.
    pub(super) fn open_in_mode(
        link: &FileLink,
        major_mode: &'static MajorMode,
        width: usize,
        height: usize,
    ) -> io::Result<Self> {
        let loaded = load_buffer_text(link, major_mode, width)?;
        let (mut bytes, delta_rows) = (loaded.plain, loaded.styled.map(Arc::new));
        crate::input_safety::sanitize_bytes(&mut bytes);
        let mut line_starts = Vec::new();
        let mut link_lines = HashSet::new();
        if !bytes.is_empty() {
            line_starts.push(0);
            for (index, byte) in bytes.iter().enumerate() {
                if (*byte == b'[' && bytes.get(index + 1) == Some(&b'['))
                    || (*byte == b'h' && bytes[index..].starts_with(b"http"))
                {
                    link_lines.insert(line_starts.len());
                }
                if *byte == b'\n' && index + 1 < bytes.len() {
                    line_starts.push(index + 1);
                }
            }
        }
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
        let viewport = height.saturating_sub(2);
        let top = point.saturating_sub(1).saturating_sub(viewport / 2);
        let path = link.path.clone();
        let path_label = super::buffer_label(major_mode, &path, link.revision.as_deref());
        let modified = fs::metadata(&path)
            .and_then(|metadata| metadata.modified())
            .ok();
        let modified_label = modified
            .map(|modified| super::format_modified_label(modified.into(), chrono::Local::now()));
        let bytes = Arc::new(bytes);
        let (outline_tx, outline_rx) = mpsc::channel();
        let outline_bytes = Arc::clone(&bytes);
        if let Some(symbols) = initial_outline {
            let _ = outline_tx.send(prepare_outline(symbols, total));
        } else {
            spawn_named("ov-source-outline", move || {
                let symbols = source_outline::parse(major_mode, &outline_bytes);
                let _ = outline_tx.send(prepare_outline(symbols, total));
            });
        }
        let full_eligible =
            delta_rows.is_none() && full_cache_eligible(major_mode, bytes.len(), total);
        let typed_eligible = delta_rows.is_none() && major_mode.highlight().typed_rows();
        let (request_tx, request_rx) = mpsc::channel::<Request>();
        let (result_tx, result_rx) = mpsc::channel::<HighlightResult>();
        let setup = WorkerSetup {
            source: Arc::clone(&bytes),
            path: path.clone(),
            total,
            delta_rows,
            full_eligible,
            typed_eligible,
            syntax: major_mode.highlight().syntax(),
        };
        let worker_setup = Box::new(setup.clone());
        let worker_token = Arc::new(());
        spawn_highlight_worker(setup, request_rx, result_tx, Arc::clone(&worker_token))?;
        let mut view = Self {
            major_mode,
            path: link.path.clone(),
            path_label,
            modified_label,
            modified,
            revision: link.revision.clone(),
            total,
            top,
            point,
            current_line_highlight: CurrentLineHighlight::default(),
            point_column: None,
            width,
            height,
            source: Arc::clone(&bytes),
            line_starts,
            link_lines,
            marks: Vec::new(),
            link_landing: None,
            link_flash: None,
            landing_target: link.search.clone(),
            mark_picker: None,
            external_picker_rows: None,
            mode: SourceMode::Source,
            cache: HashMap::new(),
            typed_cache: HashMap::new(),
            pending: HashSet::new(),
            request: request_tx,
            result: result_rx,
            worker_setup,
            highlighting: true,
            worker_token,
            error: None,
            results_backlog: false,
            #[cfg(test)]
            full_eligible,
            full_pending: full_eligible,
            fully_cached: false,
            outline: Vec::new(),
            outline_parents: Vec::new(),
            outline_at_line: Vec::new(),
            outline_result: outline_rx,
            outline_ready: false,
            folded: HashSet::new(),
            fold_markers: HashSet::new(),
            zoom: None,
            visible: VisibleLines::rebuild(total, &[], &HashSet::new(), None),
            picker: None,
            tree_selected: 0,
            tree_top: 0,
            last_tree_click: None,
            recenter_step: 0,
            header: HeaderLine::default(),
            comment_links: HashMap::new(),
            visible_links: Vec::new(),
            hovered_link: None,
            pending_link: None,
            echo_message: notice,
        };
        view.request_visible();
        Ok(view)
    }

    pub(super) fn viewport(&self) -> usize {
        let external_menu = self.external_picker_rows.is_some();
        let panel_active = self.picker_rows() > 0 || external_menu || self.search().is_some();
        self.height.saturating_sub(
            3 + self.picker_rows()
                + self.external_picker_rows.unwrap_or(0)
                + usize::from(panel_active),
        )
    }

    pub(super) fn set_external_picker_rows(&mut self, rows: Option<usize>) {
        self.external_picker_rows = rows;
        self.top = self.top.min(self.max_top());
        self.request_visible();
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
        self.marks.iter().any(|mark| mark.line == self.point)
    }

    pub(super) fn editor_column(&self) -> usize {
        self.point_column
            .filter(|(line, _)| *line == self.point)
            .map_or(1, |(_, column)| column)
    }

    pub(super) fn restore_external_mark(&mut self, mark: SourceMark) {
        self.restore_mark(mark);
    }

    fn scroll_content_from_mouse(&mut self, mouse: MouseEvent) {
        if (1..=self.viewport()).contains(&(mouse.row as usize)) {
            if let Some(direction) = wheel_direction(mouse.kind) {
                self.scroll(direction);
            }
        }
    }

    fn handle_picker_mouse(&mut self, mouse: MouseEvent) {
        let rows = self.picker_rows();
        let results_row = PanelRows::after_viewport(1, self.viewport(), self.height).results;
        let changed = if let Some(picker) = &mut self.mark_picker {
            picker.mouse(mouse.kind, mouse.row as usize, results_row, rows)
        } else if let Some(picker) = &mut self.picker {
            picker.mouse(mouse.kind, mouse.row as usize, results_row, rows)
        } else if let Some(search) = self.search_mut() {
            search.mouse(mouse.kind, mouse.row as usize, results_row, rows)
        } else {
            false
        };
        if changed {
            if self.mark_picker.is_some() {
                self.preview_mark_picker();
            } else if self.picker.is_some() {
                self.preview_picker();
            } else {
                self.search_mut().unwrap().rebase_if_wrapped();
                self.preview_search();
            }
        } else {
            self.scroll_content_from_mouse(mouse);
        }
    }

    fn visible_row(&self) -> usize {
        self.visible.row_of(self.point).unwrap_or(0)
    }

    fn rebuild_visibility(&mut self, screen_offset: usize) {
        self.fold_markers = self
            .folded
            .iter()
            .filter_map(|index| self.outline.get(*index).map(|symbol| symbol.line))
            .collect();
        self.visible = VisibleLines::rebuild(self.total, &self.outline, &self.folded, self.zoom);
        self.point = self.visible.nearest(self.point).unwrap_or(1);
        self.top = self
            .visible_row()
            .saturating_sub(screen_offset)
            .min(self.max_top());
        self.request_visible();
    }

    fn reveal_line(&mut self, line: usize) {
        if self.visible.row_of(line).is_some() {
            return;
        }
        if let Some(index) = self.zoom {
            let symbol = &self.outline[index];
            if line < symbol.line || line > symbol.end_line {
                self.zoom = None;
            }
        }
        self.folded.retain(|index| {
            self.outline
                .get(*index)
                .is_none_or(|symbol| line <= symbol.line || line > symbol.end_line)
        });
        self.rebuild_visibility(0);
    }

    fn set_fold(&mut self, index: usize, fold: Option<bool>) {
        let Some(symbol) = self.outline.get(index) else {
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

    /// `M-<right>` and `M-<left>`: fold or unfold every symbol nested in the
    /// symbol at point, at every depth, leaving that symbol open. A top-level
    /// symbol with nothing nested in it, or point outside every symbol,
    /// applies to every symbol in the file. Returns false when a nested
    /// symbol has nothing nested in it.
    fn set_child_folds(&mut self, fold: bool) -> bool {
        let index = self.current_symbol_index();
        let subtree = index.map(|index| {
            let depth = self.outline[index].depth;
            let end = self.outline[index + 1..]
                .iter()
                .position(|symbol| symbol.depth <= depth)
                .map_or(self.outline.len(), |count| index + 1 + count);
            (index, end)
        });
        let (root, range) = match subtree {
            Some((index, end)) if end > index + 1 => (Some(index), index + 1..end),
            Some((index, _)) if self.parent_index(index).is_some() => return false,
            _ => (None, 0..self.outline.len()),
        };
        let screen_offset = self.visible_row().saturating_sub(self.top);
        let mut changed = root.is_some_and(|root| self.folded.remove(&root));
        for index in range {
            let symbol = &self.outline[index];
            if symbol.end_line <= symbol.line {
                continue;
            }
            changed |= if fold {
                self.folded.insert(index)
            } else {
                self.folded.remove(&index)
            };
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
                .map(|index| &self.outline[*index])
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
        if let Some(line) = self.outline.get(index).map(|symbol| symbol.line) {
            self.push_mark(self.current_mark());
            self.point = line;
            self.zoom = Some(index);
            self.folded.retain(|folded| {
                self.outline
                    .get(*folded)
                    .is_none_or(|symbol| line <= symbol.line || line > symbol.end_line)
            });
            self.rebuild_visibility(0);
        }
    }

    fn widen(&mut self) {
        if self.zoom.take().is_some() {
            let offset = self.visible_row().saturating_sub(self.top);
            self.rebuild_visibility(offset);
        }
    }

    fn select_current_symbol(&mut self) {
        // The innermost symbol enclosing point, as the header shows it; the
        // last symbol starting above point only when none encloses it.
        self.tree_selected = self.current_symbol_index().unwrap_or_else(|| {
            self.outline
                .partition_point(|symbol| symbol.line <= self.point)
                .saturating_sub(1)
        });
        self.ensure_tree_visible();
    }

    fn tree_rows(&self) -> usize {
        self.height
            .saturating_sub(
                3 + self.external_picker_rows.unwrap_or(0)
                    + usize::from(
                        self.tree_search().is_some() || self.external_picker_rows.is_some(),
                    ),
            )
            .max(1)
    }

    fn start_tree_search(&mut self, reverse: bool) {
        self.set_tree_search(Some(SourceTreeSearch {
            query: String::new(),
            input_cursor: 0,
            matches: Vec::new(),
            selected: 0,
            origin_selected: self.tree_selected,
            origin_top: self.tree_top,
            reverse,
        }));
        self.ensure_tree_visible();
    }

    fn refresh_tree_search(&mut self) {
        let Some(search) = self.tree_search() else {
            return;
        };
        let matcher = HeadingMatcher::new(&search.query);
        let matches: Vec<_> = if search.query.is_empty() {
            Vec::new()
        } else {
            self.outline
                .iter()
                .enumerate()
                .filter(|(_, symbol)| matcher.matches(&symbol.qualified))
                .map(|(index, _)| index)
                .collect()
        };
        let selected = if search.reverse {
            matches
                .partition_point(|index| *index <= search.origin_selected)
                .saturating_sub(1)
        } else {
            matches
                .partition_point(|index| *index < search.origin_selected)
                .min(matches.len().saturating_sub(1))
        };
        let search = self.tree_search_mut().unwrap();
        search.matches = matches;
        search.selected = selected;
        if let Some(&index) = search.matches.get(selected) {
            self.tree_selected = index;
            self.ensure_tree_visible();
        }
    }

    fn step_tree_search(&mut self, amount: isize, wrap: bool) {
        if let Some(search) = self.tree_search_mut() {
            if search.step(amount, wrap) {
                self.tree_selected = search.matches[search.selected];
                self.ensure_tree_visible();
            }
        }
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
        self.outline_at_line
            .get(self.point)
            .copied()
            .filter(|index| *index != usize::MAX)
    }

    fn sibling_index(&self, index: usize, forward: bool) -> Option<usize> {
        let depth = self.outline.get(index)?.depth;
        if forward {
            self.outline
                .iter()
                .enumerate()
                .skip(index + 1)
                .take_while(|(_, symbol)| symbol.depth >= depth)
                .find(|(_, symbol)| symbol.depth == depth)
                .map(|(index, _)| index)
        } else {
            self.outline[..index]
                .iter()
                .enumerate()
                .rev()
                .take_while(|(_, symbol)| symbol.depth >= depth)
                .find(|(_, symbol)| symbol.depth == depth)
                .map(|(index, _)| index)
        }
    }

    fn parent_index(&self, index: usize) -> Option<usize> {
        let depth = self.outline.get(index)?.depth;
        self.outline[..index]
            .iter()
            .rposition(|symbol| symbol.depth < depth)
    }

    fn move_symbol(&mut self, forward: bool) {
        if let Some(next) = self
            .current_symbol_index()
            .and_then(|index| self.sibling_index(index, forward))
        {
            let line = self.outline[next].line;
            if self.zoom.is_none_or(|zoom| {
                let root = &self.outline[zoom];
                line >= root.line && line <= root.end_line
            }) {
                self.jump_to(line);
            }
        }
    }

    fn up_symbol(&mut self) {
        if let Some(index) = self.current_symbol_index() {
            let target = if self.point == self.outline[index].line {
                if self.zoom == Some(index) {
                    if let Some(parent) = self.parent_index(index) {
                        self.zoom_to(parent);
                    } else {
                        self.widen();
                    }
                    return;
                }
                self.parent_index(index)
                    .map(|parent| self.outline[parent].line)
            } else {
                Some(self.outline[index].line)
            };
            if let Some(target) = target {
                self.jump_to(target);
            }
        }
    }

    fn recenter(&mut self) {
        let rows = self.viewport().max(1);
        let target = match self.recenter_step {
            0 => rows / 2,
            1 => 0,
            _ => rows - 1,
        };
        self.top = self
            .visible_row()
            .saturating_sub(target)
            .min(super::eof_max_top(0, self.visible.len, rows));
        self.recenter_step = (self.recenter_step + 1) % 3;
        self.request_visible();
    }

    fn recenter_tree(&mut self) {
        let rows = self.tree_rows();
        let target = match self.recenter_step {
            0 => rows / 2,
            1 => 0,
            _ => rows - 1,
        };
        self.tree_top = self
            .tree_selected
            .saturating_sub(target)
            .min(self.outline.len().saturating_sub(rows));
        self.recenter_step = (self.recenter_step + 1) % 3;
    }

    /// The link under the pointer on screen, if any.
    fn link_hit_at(&self, mouse: crossterm::event::MouseEvent) -> Option<&LinkHit> {
        self.visible_links.iter().find(|hit| {
            hit.row == mouse.row as usize && (hit.start..hit.end).contains(&(mouse.column as usize))
        })
    }

    /// The one hover update: the link under the pointer (or none) is
    /// highlighted. Motion and clicks both call it.
    fn update_hover(&mut self, mouse: crossterm::event::MouseEvent) {
        self.hovered_link = self
            .link_hit_at(mouse)
            .map(|hit| (hit.row, hit.start, hit.end));
    }

    fn header_mouse(&mut self, mouse: crossterm::event::MouseEvent) -> bool {
        if mouse.kind == MouseEventKind::Moved && mouse.row != 0 {
            self.header.set_hover(None);
            return false;
        }
        if mouse.row != 0 {
            return false;
        }
        let hit = self.header.hit(mouse.column as usize);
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

    fn ensure_tree_visible(&mut self) {
        let rows = self.tree_rows();
        if self.tree_selected < self.tree_top {
            self.tree_top = self.tree_selected;
        } else if self.tree_selected >= self.tree_top + rows {
            self.tree_top = self.tree_selected + 1 - rows;
        }
    }

    fn move_tree(&mut self, delta: isize) {
        if !self.outline.is_empty() {
            self.tree_selected = self
                .tree_selected
                .saturating_add_signed(delta)
                .min(self.outline.len() - 1);
            self.ensure_tree_visible();
        }
    }

    fn scroll_tree(&mut self, delta: isize) {
        let rows = self.tree_rows();
        if self.outline.len() <= rows {
            self.move_tree(delta);
            return;
        }
        self.tree_top = self
            .tree_top
            .saturating_add_signed(delta)
            .min(self.outline.len().saturating_sub(rows));
        if !self.outline.is_empty() {
            self.tree_selected = self.tree_selected.clamp(
                self.tree_top,
                (self.tree_top + rows - 1).min(self.outline.len() - 1),
            );
        }
    }

    fn accept_tree(&mut self) {
        if let Some(symbol) = self.outline.get(self.tree_selected) {
            let line = symbol.line;
            self.set_tree_only(false);
            self.jump_to(line);
        }
    }

    fn picker_rows(&self) -> usize {
        if self.external_picker_rows.is_some() {
            return 0;
        }
        if self.picker.is_some() || self.mark_picker.is_some() {
            self.height.saturating_sub(3) / 2
        } else if self.search().is_some() {
            line_search_result_rows(self.height)
        } else {
            0
        }
    }

    fn current_mark(&self) -> SourceMark {
        SourceMark {
            line: self.point,
            screen_offset: self.visible_row().saturating_sub(self.top),
        }
    }

    fn push_mark(&mut self, mark: SourceMark) {
        if self.marks.last() != Some(&mark) {
            self.marks.push(mark);
            if self.marks.len() > 64 {
                self.marks.remove(0);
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
        self.link_flash = Some(super::LinkPulse::new(
            self.point,
            needle.unwrap_or_default(),
        ));
    }

    pub(super) fn pulse_current_line(&mut self) {
        self.link_flash = Some(super::LinkPulse::new(self.point, String::new()));
    }

    pub(super) fn record_landing_mark(&mut self) {
        let mark = self.current_mark();
        self.push_mark(mark);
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
        if let Some(pulse) = &mut self.link_flash {
            if pulse.finished(now) {
                self.link_flash = None;
                return true;
            }
            return pulse.advance(now);
        }
        false
    }

    #[cfg(test)]
    pub(super) fn record_link_origin(&mut self) {
        self.push_mark(self.current_mark());
    }

    fn fold_layout(&self) -> FoldLayout {
        FoldLayout {
            folded: self.folded.clone(),
            zoom: self.zoom,
        }
    }

    /// Undo a cancelled preview: the folds and zoom it opened, then point.
    fn restore_origin(&mut self, layout: FoldLayout, mark: SourceMark) {
        if layout.folded != self.folded || layout.zoom != self.zoom {
            self.folded = layout.folded;
            self.zoom = layout.zoom;
            self.rebuild_visibility(mark.screen_offset);
        }
        self.restore_mark(mark);
    }

    fn restore_mark(&mut self, mark: SourceMark) {
        self.point = mark.line.clamp(1, self.total.max(1));
        self.reveal_line(self.point);
        // A mark saved in a taller view keeps point on screen in a picker preview.
        let screen_offset = mark.screen_offset.min(self.viewport().saturating_sub(1));
        self.top = self
            .visible_row()
            .saturating_sub(screen_offset)
            .min(self.max_top());
        self.request_visible();
    }

    fn jump_to(&mut self, line: usize) {
        if line.clamp(1, self.total.max(1)) != self.point {
            self.push_mark(self.current_mark());
        }
        self.go_to(line);
    }

    fn source_line(&self, line: usize) -> String {
        let Some(&start) = self.line_starts.get(line.saturating_sub(1)) else {
            return String::new();
        };
        let end = self
            .line_starts
            .get(line)
            .copied()
            .unwrap_or(self.source.len());
        String::from_utf8_lossy(&self.source[start..end])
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
        let Some(&start) = self.line_starts.get(line.saturating_sub(1)) else {
            return std::borrow::Cow::Borrowed("");
        };
        let end = self
            .line_starts
            .get(line)
            .copied()
            .unwrap_or(self.source.len());
        String::from_utf8_lossy(&self.source[start..end])
    }

    /// Link spans of a source line at display column 0, cached per line.
    /// Lines without `[[` or `http` never reach the parser.
    fn comment_link_line(&mut self, line: usize) -> Option<&[LinkHit]> {
        if !self.link_lines.contains(&line) {
            return None;
        }
        if !self.comment_links.contains_key(&line) {
            let spans = comment_link_spans(&self.source_line_text(line), 0);
            self.comment_links.insert(line, spans);
        }
        self.comment_links
            .get(&line)
            .map(Vec::as_slice)
            .filter(|spans| !spans.is_empty())
    }

    pub(super) fn take_pending_link(&mut self) -> Option<(String, bool)> {
        self.pending_link.take()
    }

    pub(super) fn link_path(&self) -> &std::path::Path {
        &self.path
    }

    pub(super) fn xref_context(&self) -> (PathBuf, usize, Option<usize>, String) {
        (
            self.path.clone(),
            self.point,
            self.point_column
                .filter(|(line, _)| *line == self.point)
                .map(|(_, column)| column),
            self.source_line(self.point),
        )
    }

    pub(super) fn set_echo_message(&mut self, status: String) {
        self.echo_message = Some(status);
    }

    pub(super) fn clear_echo_message(&mut self) {
        self.echo_message = None;
    }

    pub(super) fn echo_message(&self) -> Option<&str> {
        self.echo_message.as_deref().or(self.error.as_deref())
    }

    fn colored_source_line(&self, line: usize) -> String {
        let index = line.saturating_sub(1);
        self.cache
            .get(&(index / CHUNK))
            .and_then(|rows| rows.get(index % CHUNK))
            .cloned()
            .unwrap_or_else(|| self.source_line(line))
    }

    /// A result-list row for `line` whose text starts at display column
    /// `origin`, with comment links styled in place, and their hits at `row`,
    /// `marker` columns further right.
    fn list_source_line(
        &self,
        line: usize,
        origin: usize,
        row: usize,
        marker: usize,
    ) -> (String, Vec<LinkHit>) {
        if !self.link_lines.contains(&line) {
            return (self.colored_source_line(line), Vec::new());
        }
        let raw = self.source_line_text(line);
        let raw = raw.trim_end_matches(['\r', '\n']);
        let mut spans = comment_link_spans(raw, origin);
        let index = line.saturating_sub(1);
        let styled = style_link_columns(
            self.cache
                .get(&(index / CHUNK))
                .and_then(|rows| rows.get(index % CHUNK))
                .map_or(raw, String::as_str),
            &spans,
            origin,
        );
        for hit in &mut spans {
            hit.row = row;
            hit.start += marker;
            hit.end += marker;
        }
        (styled, spans)
    }

    fn visible_mark_chunks(&self) -> Vec<usize> {
        let rows = self.picker_rows();
        if let Some(picker) = &self.mark_picker {
            let first = first_visible_match(picker.matches.len(), picker.selected, rows);
            picker.matches[first..]
                .iter()
                .take(rows)
                .map(|&index| self.marks[index].line.saturating_sub(1) / CHUNK)
                .collect()
        } else if let Some(search) = self.search() {
            let first = first_visible_match(search.matches.len(), search.selected, rows);
            search.matches[first..]
                .iter()
                .take(rows)
                .map(|line| line.saturating_sub(1) / CHUNK)
                .collect()
        } else {
            Vec::new()
        }
    }

    fn refresh_search(&mut self) {
        let Some(search) = self.search() else { return };
        let query = search.query.clone();
        let origin = search.anchor_line;
        let reverse = search.reverse;
        let mut matches = Vec::new();
        if !query.is_empty() {
            if let Ok(regex) = RegexBuilder::new(&regex::escape(&query))
                .case_insensitive(true)
                .build()
            {
                let (from, to) = self.zoom.and_then(|index| self.outline.get(index)).map_or(
                    (0, self.source.len()),
                    |symbol| {
                        let from = self.line_starts.get(symbol.line - 1).copied().unwrap_or(0);
                        let to = self
                            .line_starts
                            .get(symbol.end_line)
                            .copied()
                            .unwrap_or(self.source.len());
                        (from, to)
                    },
                );
                for found in regex.find_iter(&self.source[from..to]) {
                    let line = self
                        .line_starts
                        .partition_point(|start| *start <= from + found.start());
                    if matches.last() != Some(&line) {
                        matches.push(line);
                    }
                }
            }
        }
        let selected = initial_search_selection(&matches, origin, reverse);
        let (selected, wrap_start) = rotate_line_matches(&mut matches, origin, selected, reverse);
        let origin = {
            let search = self.search_mut().unwrap();
            search.matches = matches;
            search.selected = selected;
            search.wrap_start = wrap_start;
            search.rebase_if_wrapped();
            search.origin
        };
        if query.is_empty() {
            self.restore_mark(origin);
        } else {
            self.preview_search();
        }
    }

    fn preview_search(&mut self) {
        if let Some(line) = self
            .search()
            .and_then(|search| search.matches.get(search.selected))
            .copied()
        {
            self.go_to(line);
        } else {
            self.request_visible();
        }
    }

    fn start_search(&mut self, reverse: bool) {
        let origin = self.current_mark();
        self.set_search(Some(SourceSearch {
            query: String::new(),
            input_cursor: 0,
            matches: Vec::new(),
            selected: 0,
            wrap_start: 0,
            origin,
            layout: self.fold_layout(),
            anchor_line: origin.line,
            reverse,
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

    fn switch_search_direction(&mut self, reverse: bool) {
        let Some(search) = self.search_mut() else {
            return;
        };
        if search.reverse == reverse {
            if !search.matches.is_empty() {
                self.step_search(if reverse { -1 } else { 1 }, false);
            }
            return;
        }
        search.anchor_line = search
            .matches
            .get(search.selected)
            .copied()
            .unwrap_or(search.anchor_line);
        (search.selected, search.wrap_start) = switch_line_match_direction(
            &mut search.matches,
            search.anchor_line,
            search.selected,
            search.wrap_start,
            search.reverse,
        );
        search.reverse = reverse;
        self.preview_search();
    }

    fn complete_selected_search_word(&mut self) {
        let Some(search) = self.search() else { return };
        let Some(&line) = search.matches.get(search.selected) else {
            return;
        };
        let content = super::strip_ansi(&self.colored_source_line(line));
        let search = self.search_mut().unwrap();
        let cursor = search.query[..search.input_cursor].chars().count();
        if let Some(cursor) = complete_search_word(&mut search.query, cursor, &content) {
            search.input_cursor = char_to_byte(&search.query, cursor);
            self.refresh_search();
        }
    }

    fn refresh_mark_picker(&mut self) {
        let Some(picker) = &self.mark_picker else {
            return;
        };
        let matcher = HeadingMatcher::new(&picker.query);
        let selected_mark = picker.matches.get(picker.selected).copied();
        let mut matches: Vec<_> = (0..self.marks.len())
            .filter(|index| {
                let mark = self.marks[*index];
                let text = format!("{} {}", mark.line, self.source_line(mark.line));
                matcher.matches(&text)
            })
            .collect();
        matches.sort_by_key(|index| (self.marks[*index].line, std::cmp::Reverse(*index)));
        let selected = selected_mark
            .and_then(|mark| matches.iter().position(|index| *index == mark))
            .unwrap_or(0);
        let picker = self.mark_picker.as_mut().unwrap();
        picker.matches = matches;
        picker.selected = selected;
        self.preview_mark_picker();
    }

    fn preview_mark_picker(&mut self) {
        let mark = self
            .mark_picker
            .as_ref()
            .and_then(|picker| picker.matches.get(picker.selected))
            .map(|index| self.marks[*index]);
        if let Some(mark) = mark {
            self.restore_mark(mark);
        }
    }

    fn refresh_picker(&mut self) {
        let Some(picker) = &mut self.picker else {
            return;
        };
        let matcher = HeadingMatcher::new(&picker.query);
        picker.matches = self
            .outline
            .iter()
            .enumerate()
            .filter(|(_, symbol)| matcher.matches(&symbol.qualified))
            .map(|(index, _)| index)
            .collect();
        picker.selected = picker.selected.min(picker.matches.len().saturating_sub(1));
        self.preview_picker();
    }

    fn preview_picker(&mut self) {
        let line = self
            .picker
            .as_ref()
            .and_then(|picker| picker.matches.get(picker.selected))
            .map(|index| self.outline[*index].line);
        if let Some(line) = line {
            self.go_to(line);
        }
    }

    fn request_visible(&mut self) {
        if self.total == 0 {
            return;
        }
        if self.visible.line_at(self.top).is_none() {
            return;
        }
        let mut needed = Vec::new();
        let mut seen = HashSet::new();
        let end = (self.top + self.viewport()).min(self.visible.len);
        let prefetch = self.viewport().clamp(8, 32);
        let nearby = self.top.saturating_sub(prefetch)..self.top;
        let ahead = end..(end + prefetch).min(self.visible.len);
        for row in (self.top..end).chain(ahead).chain(nearby.rev()) {
            if let Some(line) = self.visible.line_at(row) {
                let chunk = (line - 1) / CHUNK;
                if seen.insert(chunk) && !self.cache.contains_key(&chunk) {
                    needed.push(chunk);
                }
            }
        }
        for chunk in self.visible_mark_chunks() {
            if seen.insert(chunk) && !self.cache.contains_key(&chunk) {
                needed.push(chunk);
            }
        }
        if needed.is_empty() || needed.iter().all(|chunk| self.pending.contains(chunk)) {
            return;
        }
        self.pending = needed.iter().copied().collect();
        let _ = self.request.send(Request { chunks: needed });
    }

    pub(super) fn first_viewport_ready(&self) -> bool {
        if self.tree_only() {
            return true;
        }
        let end = (self.top + self.viewport()).min(self.visible.len);
        (self.top..end).all(|row| {
            self.visible
                .line_at(row)
                .is_none_or(|line| self.cache.contains_key(&((line - 1) / CHUNK)))
        })
    }

    #[cfg(test)]
    pub(super) fn first_viewport_has_syntax_color(&self) -> bool {
        let end = (self.top + self.viewport()).min(self.visible.len);
        (self.top..end)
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
        while !self.first_viewport_ready() {
            self.poll();
            if permit.cancelled() {
                return Err("cancelled".to_owned());
            }
            if Instant::now() >= permit.deadline() {
                return Err("initial syntax rendering timed out".to_owned());
            }
            thread::sleep(Duration::from_millis(1));
        }
        Ok(())
    }

    pub(super) fn poll(&mut self) -> bool {
        let mut changed = false;
        if let Ok(outline) = self.outline_result.try_recv() {
            self.outline = outline.symbols;
            self.outline_parents = outline.parents;
            self.outline_at_line = outline.at_line;
            self.outline_ready = true;
            self.rebuild_visibility(self.visible_row().saturating_sub(self.top));
            self.refresh_picker();
            if self.tree_only() {
                self.select_current_symbol();
                self.refresh_tree_search();
            }
            changed = true;
        }
        // Take a bounded number of worker results per poll, so no producer
        // can keep the UI thread from drawing; the rest wait for the next
        // turn of the event loop.
        self.results_backlog = false;
        for taken in 0.. {
            if taken == MAX_RESULTS_PER_POLL {
                self.results_backlog = true;
                break;
            }
            let result = match self.result.try_recv() {
                Ok(result) => result,
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    if !self.pending.is_empty() {
                        self.error =
                            Some("Syntax highlighting stopped; showing plain text".to_owned());
                        for chunk in self.pending.drain().collect::<Vec<_>>() {
                            let first = chunk * CHUNK + 1;
                            let last = (first + CHUNK).min(self.total + 1);
                            let rows = (first..last).map(|line| self.source_line(line)).collect();
                            self.cache.insert(chunk, rows);
                        }
                        changed = true;
                    }
                    break;
                }
            };
            match result {
                HighlightResult::FullComplete(result) => {
                    if !self.full_pending {
                        continue;
                    }
                    self.full_pending = false;
                    match result {
                        Ok(()) if self.cache.len() == self.total.div_ceil(CHUNK) => {
                            self.pending.clear();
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
                // No generation check: this channel belongs to this view
                // alone and the source it highlights never changes, so a
                // chunk's rows are valid whichever request produced them. A
                // new file or revision gets a new view and a new channel.
                HighlightResult::Chunk { chunk, rows, typed } => {
                    let requested = self.pending.remove(&chunk);
                    let rows = match rows {
                        Ok(rows) => rows,
                        Err(error) => {
                            self.error = Some(error);
                            let first = chunk * CHUNK + 1;
                            let last = (first + CHUNK).min(self.total + 1);
                            (first..last).map(|line| self.source_line(line)).collect()
                        }
                    };
                    self.cache.insert(chunk, rows);
                    match typed {
                        Some(typed) => self.typed_cache.insert(chunk, typed),
                        None => self.typed_cache.remove(&chunk),
                    };
                    let end = (self.top + self.viewport()).min(self.visible.len);
                    changed |= requested
                        || (self.top..end).any(|row| {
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
            let visible_chunks: HashSet<_> = (self.top
                ..(self.top + self.viewport()).min(self.visible.len))
                .filter_map(|row| self.visible.line_at(row))
                .map(|line| (line - 1) / CHUNK)
                .collect();
            self.cache.retain(|chunk, _| {
                chunk.abs_diff(center) < 8
                    || visible_chunks.contains(chunk)
                    || mark_chunks.contains(chunk)
            });
            self.typed_cache
                .retain(|chunk, _| self.cache.contains_key(chunk));
        }
        changed
    }

    pub(super) fn waiting(&self) -> bool {
        !self.pending.is_empty() || self.results_backlog || self.full_pending
    }

    /// Return true when the viewer should close.
    pub(super) fn handle(&mut self, input: Event) -> bool {
        let was_tree = self.tree_only();
        let close = self.handle_input(input);
        // The tree does not request syntax, so the contents may have missed
        // chunks (after a resize or a jump) while it was open.
        if was_tree && !self.tree_only() {
            self.request_visible();
        }
        close
    }

    fn handle_input(&mut self, input: Event) -> bool {
        if let Event::Mouse(mouse) = &input {
            if self.header_mouse(*mouse) {
                return false;
            }
            if matches!(
                mouse.kind,
                MouseEventKind::Moved | MouseEventKind::Down(MouseButton::Left)
            ) {
                self.update_hover(*mouse);
            } else if matches!(
                mouse.kind,
                MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
            ) {
                self.hovered_link = None;
            }
            if mouse.kind == MouseEventKind::Down(MouseButton::Left) {
                if let Some(hit) = self.link_hit_at(*mouse) {
                    self.pending_link = Some((
                        hit.target.clone(),
                        mouse.modifiers.contains(KeyModifiers::ALT),
                    ));
                    return false;
                }
            }
        }
        if self.tree_only() {
            if self.tree_search().is_some() {
                match input {
                    Event::Key(key) if key.kind != KeyEventKind::Release => {
                        if key.modifiers == KeyModifiers::CONTROL && key.code == KeyCode::Char('l')
                        {
                            self.recenter_tree();
                            return false;
                        }
                        if key.code == KeyCode::Esc
                            || key.modifiers.contains(KeyModifiers::CONTROL)
                                && key.code == KeyCode::Char('g')
                        {
                            let search = self.take_tree_search().unwrap();
                            self.tree_selected = search.origin_selected;
                            self.tree_top = search.origin_top;
                            return false;
                        }
                        if key.code == KeyCode::Enter {
                            self.set_tree_search(None);
                            return false;
                        }
                        if key.modifiers == KeyModifiers::CONTROL
                            && matches!(key.code, KeyCode::Char('s') | KeyCode::Char('r'))
                        {
                            let reverse = key.code == KeyCode::Char('r');
                            self.tree_search_mut().unwrap().reverse = reverse;
                            self.step_tree_search(if reverse { -1 } else { 1 }, false);
                            return false;
                        }
                        if let Some(direction) = selection_key_direction(key) {
                            self.step_tree_search(direction, selection_key_wrap(key));
                        } else {
                            let search = self.tree_search_mut().unwrap();
                            if edit_query(&mut search.query, &mut search.input_cursor, key)
                                == QueryEdit::Changed
                            {
                                self.refresh_tree_search();
                            }
                        }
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
                        self.recenter_tree();
                        return false;
                    }
                    if key.modifiers == KeyModifiers::CONTROL
                        && matches!(key.code, KeyCode::Char('s') | KeyCode::Char('r'))
                        || key.modifiers.is_empty() && key.code == KeyCode::Char('/')
                    {
                        self.start_tree_search(key.code == KeyCode::Char('r'));
                        return false;
                    }
                    if key.modifiers.contains(KeyModifiers::CONTROL)
                        && key.code == KeyCode::Char('g')
                    {
                        self.set_tree_only(false);
                        return false;
                    }
                    // Shift only makes another character, so S-<down> is not <down>.
                    if !(key.modifiers.is_empty()
                        || key.modifiers == KeyModifiers::SHIFT
                            && matches!(key.code, KeyCode::Char(_) | KeyCode::BackTab))
                    {
                        return false;
                    }
                    if matches!(key.code, KeyCode::Esc | KeyCode::Char('t')) {
                        self.set_tree_only(false);
                        return false;
                    }
                    let page = self.height.saturating_sub(3).max(1) as isize;
                    match key.code {
                        KeyCode::Enter => self.accept_tree(),
                        KeyCode::Char('z') => {
                            let index = self.tree_selected;
                            self.set_tree_only(false);
                            self.zoom_to(index);
                        }
                        KeyCode::Char('w') => {
                            self.set_tree_only(false);
                            self.widen();
                        }
                        KeyCode::Tab => self.set_fold(self.tree_selected, None),
                        KeyCode::Right => self.set_fold(self.tree_selected, Some(false)),
                        KeyCode::BackTab | KeyCode::Left => {
                            self.set_fold(self.tree_selected, Some(true))
                        }
                        KeyCode::Up | KeyCode::Char('j') => self.move_tree(-1),
                        KeyCode::Down | KeyCode::Char('k') => self.move_tree(1),
                        KeyCode::PageUp => self.move_tree(-(half_page(page as usize) as isize)),
                        KeyCode::PageDown => self.move_tree(half_page(page as usize) as isize),
                        KeyCode::Char(' ') => self.move_tree(page),
                        KeyCode::Char('l') | KeyCode::Char('n') => {
                            if let Some(next) = self.sibling_index(self.tree_selected, true) {
                                self.tree_selected = next;
                                self.ensure_tree_visible();
                            }
                        }
                        KeyCode::Char('h') | KeyCode::Char('p') => {
                            if let Some(previous) = self.sibling_index(self.tree_selected, false) {
                                self.tree_selected = previous;
                                self.ensure_tree_visible();
                            }
                        }
                        KeyCode::Char('u') => {
                            if let Some(parent) = self.parent_index(self.tree_selected) {
                                self.tree_selected = parent;
                                self.ensure_tree_visible();
                            }
                        }
                        KeyCode::Char('g') => self.move_tree(-(self.outline.len() as isize)),
                        KeyCode::Char('G') => self.move_tree(self.outline.len() as isize),
                        _ => {}
                    }
                }
                Event::Mouse(mouse) => match mouse.kind {
                    MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                        self.scroll_tree(wheel_direction(mouse.kind).unwrap())
                    }
                    MouseEventKind::Down(MouseButton::Left)
                        if (1..=self.tree_rows()).contains(&(mouse.row as usize)) =>
                    {
                        let selected = self.tree_top + mouse.row as usize - 1;
                        if selected < self.outline.len() {
                            self.tree_selected = selected;
                            let now = Instant::now();
                            let double_click = self.last_tree_click.is_some_and(|(when, index)| {
                                index == selected
                                    && now.duration_since(when) < Duration::from_millis(400)
                            });
                            self.last_tree_click = Some((now, selected));
                            if double_click {
                                self.accept_tree();
                            }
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
                    if key.modifiers == KeyModifiers::CONTROL && key.code == KeyCode::Char('l') {
                        self.recenter();
                        return false;
                    }
                    if key.code == KeyCode::Esc
                        || key.modifiers.contains(KeyModifiers::CONTROL)
                            && key.code == KeyCode::Char('g')
                    {
                        let search = self.take_search().unwrap();
                        self.restore_origin(search.layout, search.origin);
                        return false;
                    }
                    if key.code == KeyCode::Enter {
                        let search = self.take_search().unwrap();
                        if !search.matches.is_empty() && self.point != search.origin.line {
                            self.push_mark(search.origin);
                        } else if search.matches.is_empty() {
                            self.restore_origin(search.layout, search.origin);
                        }
                        self.request_visible();
                        return false;
                    }
                    if key.modifiers.contains(KeyModifiers::CONTROL)
                        && matches!(key.code, KeyCode::Char('s') | KeyCode::Char('r'))
                    {
                        let reverse = key.code == KeyCode::Char('r');
                        self.switch_search_direction(reverse);
                        return false;
                    }
                    if key.modifiers.is_empty() && key.code == KeyCode::Tab {
                        self.complete_selected_search_word();
                        return false;
                    }
                    if let Some(direction) = selection_key_direction(key) {
                        self.step_search(direction, selection_key_wrap(key));
                    } else {
                        let search = self.search_mut().unwrap();
                        if edit_query(&mut search.query, &mut search.input_cursor, key)
                            == QueryEdit::Changed
                        {
                            self.refresh_search();
                        }
                    }
                }
                Event::Mouse(mouse) => self.handle_picker_mouse(mouse),
                Event::Resize(width, height) => self.resize(width as usize, height as usize),
                _ => {}
            }
            return false;
        }
        if self.mark_picker.is_some() {
            match input {
                Event::Key(key) if key.kind != KeyEventKind::Release => {
                    if key.modifiers == KeyModifiers::CONTROL && key.code == KeyCode::Char('l') {
                        self.recenter();
                        return false;
                    }
                    if key.code == KeyCode::Esc
                        || key.modifiers.contains(KeyModifiers::CONTROL)
                            && key.code == KeyCode::Char('g')
                    {
                        let picker = self.mark_picker.take().unwrap();
                        self.restore_origin(picker.layout, picker.origin);
                        return false;
                    }
                    if key.code == KeyCode::Enter {
                        let picker = self.mark_picker.take().unwrap();
                        // Accepting a mark ends any message from before
                        // the picker opened, such as "No marks in this file".
                        self.echo_message = None;
                        if let Some(&index) = picker.matches.get(picker.selected) {
                            let mark = self.marks.remove(index);
                            self.marks.push(mark);
                            self.restore_mark(mark);
                        } else {
                            self.restore_origin(picker.layout, picker.origin);
                        }
                        return false;
                    }
                    if let Some(direction) = selection_key_direction(key) {
                        self.mark_picker
                            .as_mut()
                            .unwrap()
                            .step(direction, selection_key_wrap(key));
                        self.preview_mark_picker();
                    } else {
                        let picker = self.mark_picker.as_mut().unwrap();
                        if edit_query(&mut picker.query, &mut picker.input_cursor, key)
                            == QueryEdit::Changed
                        {
                            picker.selected = 0;
                            self.refresh_mark_picker();
                        }
                    }
                }
                Event::Mouse(mouse) => self.handle_picker_mouse(mouse),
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
                if key.modifiers == KeyModifiers::CONTROL && key.code == KeyCode::Char('l') {
                    self.recenter();
                    return false;
                }
                if key.code == KeyCode::Esc
                    || key.modifiers.contains(KeyModifiers::CONTROL)
                        && key.code == KeyCode::Char('g')
                {
                    let picker = self.picker.take().unwrap();
                    self.restore_origin(picker.layout, picker.origin);
                    return false;
                }
                if key.code == KeyCode::Enter {
                    let picker = self.picker.take().unwrap();
                    if picker.matches.is_empty() {
                        self.restore_origin(picker.layout, picker.origin);
                    } else {
                        if self.point != picker.origin.line {
                            self.push_mark(picker.origin);
                        }
                        self.go_to(self.point);
                    }
                    return false;
                }
                if key.modifiers.contains(KeyModifiers::ALT) && key.code == KeyCode::Char('t') {
                    let picker = self.picker.as_mut().unwrap();
                    picker.query.clear();
                    picker.input_cursor = 0;
                    picker.selected = 0;
                    self.refresh_picker();
                    return false;
                }
                if let Some(direction) = selection_key_direction(key) {
                    self.picker
                        .as_mut()
                        .unwrap()
                        .step(direction, selection_key_wrap(key));
                    self.preview_picker();
                } else {
                    let picker = self.picker.as_mut().unwrap();
                    if edit_query(&mut picker.query, &mut picker.input_cursor, key)
                        == QueryEdit::Changed
                    {
                        picker.selected = 0;
                        self.refresh_picker();
                    }
                }
            } else if let Event::Mouse(mouse) = input {
                self.handle_picker_mouse(mouse);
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
                if key.modifiers == KeyModifiers::CONTROL
                    && matches!(key.code, KeyCode::Char('s') | KeyCode::Char('r'))
                    || key.modifiers.is_empty() && key.code == KeyCode::Char('/')
                {
                    self.start_search(key.code == KeyCode::Char('r'));
                    return false;
                }
                if key.modifiers.contains(KeyModifiers::ALT) && key.code == KeyCode::Char('t') {
                    self.picker = Some(SymbolPicker {
                        query: String::new(),
                        input_cursor: 0,
                        matches: Vec::new(),
                        selected: 0,
                        origin: self.current_mark(),
                        layout: self.fold_layout(),
                    });
                    self.refresh_picker();
                    return false;
                }
                if key.modifiers.is_empty() && key.code == KeyCode::Char('t') {
                    if let Some(message) = self.tree_unavailable_message() {
                        self.echo_message = Some(message.to_owned());
                    } else {
                        self.set_tree_only(true);
                        self.select_current_symbol();
                    }
                    return false;
                }
                if key.modifiers.is_empty() && key.code == KeyCode::Char('b') {
                    if self.marks.last().is_some_and(|mark| {
                        self.link_landing
                            .is_some_and(|landing| landing.line == mark.line)
                            && mark.line == self.point
                    }) {
                        self.marks.pop();
                        self.link_landing = None;
                    }
                    if let Some(mark) = self.marks.pop() {
                        if self
                            .link_landing
                            .is_some_and(|landing| landing.line == mark.line)
                        {
                            self.link_landing = None;
                        }
                        self.restore_mark(mark);
                        self.pulse_current_line();
                        return false;
                    }
                }
                if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('g') {
                    return false;
                }
                if key.modifiers == KeyModifiers::ALT
                    && matches!(key.code, KeyCode::Left | KeyCode::Right)
                {
                    if !self.set_child_folds(key.code == KeyCode::Right) {
                        self.echo_message = Some("No nested symbols".to_owned());
                    }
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
                let page = self.viewport().max(1);
                match key.code {
                    KeyCode::Char('z') => {
                        if let Some(index) = self.current_symbol_index() {
                            self.zoom_to(index);
                        }
                    }
                    KeyCode::Char('w') => self.widen(),
                    KeyCode::Enter => {
                        if let Some(index) = self.current_symbol_index() {
                            self.set_fold(index, None);
                        }
                    }
                    KeyCode::Left | KeyCode::Right => {
                        if let Some(index) = self.current_symbol_index() {
                            self.set_fold(index, Some(key.code == KeyCode::Left));
                        }
                    }
                    KeyCode::Up | KeyCode::Char('j') => self.move_point(-1),
                    KeyCode::Down | KeyCode::Char('k') => self.move_point(1),
                    KeyCode::PageUp => self.move_point(-(half_page(page) as isize)),
                    KeyCode::PageDown => self.move_point(half_page(page) as isize),
                    KeyCode::Char(' ') => self.move_point(page as isize),
                    KeyCode::Char('g') => {
                        if let Some(line) = self.visible.line_at(0) {
                            self.jump_to(line);
                        }
                    }
                    KeyCode::Char('G') => {
                        if let Some(line) = self.visible.line_at(self.visible.len.saturating_sub(1))
                        {
                            self.jump_to(line);
                        }
                    }
                    KeyCode::Char('l') | KeyCode::Char('n') => self.move_symbol(true),
                    KeyCode::Char('h') | KeyCode::Char('p') => self.move_symbol(false),
                    KeyCode::Char('u') => self.up_symbol(),
                    _ => {}
                }
            }
            Event::Mouse(mouse) => match mouse.kind {
                MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                    self.scroll(wheel_direction(mouse.kind).unwrap())
                }
                MouseEventKind::Down(MouseButton::Left)
                    if (1..=self.viewport()).contains(&(mouse.row as usize)) =>
                {
                    // A click on a blank row below the end of the file has no line.
                    let Some(line) = self.visible.line_at(self.top + mouse.row as usize - 1) else {
                        return false;
                    };
                    if line <= self.total && line != self.point {
                        self.push_mark(self.current_mark());
                        self.point = line;
                    }
                    if line <= self.total {
                        let column =
                            char_column_at(&self.source_line_text(line), mouse.column as usize);
                        self.point_column = Some((line, column));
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
        // Rows are highlighted without wrapping, so they do not depend on the
        // width: the cache and the full pass survive every resize.
        self.width = width;
        self.height = height;
        self.top = self.top.min(self.max_top());
        if self.tree_only() {
            self.ensure_tree_visible();
        } else {
            self.request_visible();
        }
    }

    /// A coalesced run of arrow, page or wheel input: keys move point, the
    /// wheel scrolls, as in Org and Markdown.
    pub(super) fn apply_scroll_burst(&mut self, burst: super::ScrollBurst, amount: isize) {
        if burst.wheel_direction().is_some() {
            self.scroll(amount);
        } else {
            self.move_point(amount);
        }
    }

    /// Moves point by `delta` visible lines, as the arrow and page keys do in
    /// Org and Markdown (`App::move_by`): the view scrolls only when point
    /// would leave it, just far enough to keep point on the edge row. Point
    /// on the last line shows the end-of-file padding.
    pub(super) fn move_point(&mut self, delta: isize) {
        self.hovered_link = None;
        let row = super::step_point(self.visible_row(), delta, 0, self.visible.len);
        self.point = self.visible.line_at(row).unwrap_or(1);
        let viewport = self.viewport().max(1);
        if row < self.top {
            self.top = row;
        } else if row >= self.top + viewport {
            self.top = row + 1 - viewport;
        }
        self.top = self.top.min(self.max_top());
        if row == self.visible.len.saturating_sub(1) {
            self.top = self.max_top();
        }
        self.request_visible();
    }

    /// Scrolls the view by `delta` rows, as the wheel does in Org and
    /// Markdown (`App::apply_scroll_burst`): point stays on its line while
    /// that line is visible and otherwise sits on the nearest edge row.
    pub(super) fn scroll(&mut self, delta: isize) {
        self.hovered_link = None;
        self.top = self.top.saturating_add_signed(delta).min(self.max_top());
        let last = (self.top + self.viewport().max(1) - 1).min(self.visible.len.saturating_sub(1));
        let row = self.visible_row().clamp(self.top.min(last), last);
        self.point = self.visible.line_at(row).unwrap_or(1);
        self.request_visible();
    }

    /// The line a link into this file lands on, resolved from the text and
    /// outline already loaded. `None` while a structural target waits for
    /// the outline.
    pub(super) fn link_line(&self, link: &FileLink) -> Option<io::Result<usize>> {
        if let Some(line) = link.line {
            return Some(line_in_file(line, self.total));
        }
        let search = link.search.as_deref().unwrap_or("1");
        if source_outline::is_structural_target(search) && self.major_mode.symbols().is_some() {
            if !self.outline_ready {
                return None;
            }
            return Some(
                source_outline::resolve_target(&self.outline, search)
                    .map_err(io::Error::other)
                    .and_then(|line| {
                        line.ok_or_else(|| {
                            io::Error::new(io::ErrorKind::NotFound, format!("{search} not found"))
                        })
                    }),
            );
        }
        Some(search_line_in_bytes(&self.source, search))
    }

    /// Land on `line` as a followed link does in a freshly opened view.
    pub(super) fn land_on_link(&mut self, line: usize, search: Option<&str>) {
        self.aim_at_link(line, search);
        self.record_link_landing();
    }

    /// Move to a link's target without recording the landing, which waits
    /// until the view is shown.
    pub(super) fn aim_at_link(&mut self, line: usize, search: Option<&str>) {
        self.landing_target = search.map(str::to_owned);
        self.go_to(line);
    }

    pub(super) fn go_to(&mut self, line: usize) {
        self.point = line.clamp(1, self.total.max(1));
        self.reveal_line(self.point);
        self.top = self
            .visible_row()
            .saturating_sub(self.viewport() / 2)
            .min(self.max_top());
        self.request_visible();
    }

    pub(super) fn draw(&mut self, canvas: &mut Canvas) -> io::Result<()> {
        self.draw_at(canvas, Instant::now())
    }

    /// `draw` at an explicit time, so the landing pulse and header can be
    /// composed for a chosen instant instead of the wall clock.
    fn draw_at(&mut self, canvas: &mut Canvas, now: Instant) -> io::Result<()> {
        self.visible_links.clear();
        let line_context = if self.tree_only() {
            LineContext::Hidden
        } else if self.previewing() {
            LineContext::Picker
        } else {
            LineContext::Normal
        };
        let highlight_current_line = self
            .current_line_highlight
            .visible(self.point, line_context);
        let width = self.width;
        self.with_header(|header, view| header.draw(view, canvas, width, now));
        let content_width = self.width.saturating_sub(1);
        if self.tree_only() {
            let rows = self.tree_rows();
            if self.outline.is_empty() && rows > 0 && self.external_picker_rows.is_none() {
                let status = if self.outline_ready {
                    "No symbols found"
                } else {
                    "Parsing outline…"
                };
                canvas.text(1, 0, status, self.width);
            }
            let tree_search = self
                .tree_search()
                .filter(|_| self.external_picker_rows.is_none());
            // One matcher per frame, not one per row.
            let matcher = tree_search
                .filter(|search| !search.query.is_empty())
                .map(|search| HeadingMatcher::new(&search.query));
            for row in 0..rows {
                let Some(symbol) = self.outline.get(self.tree_top + row) else {
                    break;
                };
                let text = format!(
                    "{}{:>5}\x1b[0m  {}{}{}{}\x1b[0m",
                    faces::SEARCH_LINE.ansi,
                    symbol.line,
                    "  ".repeat(symbol.depth.min(24)),
                    SYMBOL_STYLE,
                    if self.folded.contains(&(self.tree_top + row)) {
                        "▸ "
                    } else {
                        ""
                    },
                    symbol.label
                );
                let selected = self.tree_top + row == self.tree_selected;
                canvas.text_mapped(row + 1, 0, &text, content_width);
                if let Some(matcher) = &matcher {
                    let ranges = matcher.ranges(&strip_ansi(&text)).unwrap_or_default();
                    canvas.patch_chars(row + 1, &ranges, match_patch(selected));
                }
                if selected {
                    let face = if tree_search.is_some() {
                        &faces::SEARCH_SELECTED_RESULT
                    } else {
                        &faces::SELECTED_LINE
                    };
                    canvas.fill_background(row + 1, 0, content_width, face.bg.unwrap());
                }
            }
            if let Some(search) = tree_search {
                let panel = PanelRows::after_viewport(1, rows, self.height);
                let prompt = format!(
                    "{SEARCH_PROMPT_STYLE}{} Tree search {}: \x1b[0m{}",
                    selection_counter(search.selected, search.matches.len(), self.outline.len()),
                    if search.reverse { "←" } else { "→" },
                    search_prompt(
                        &search.query,
                        search.query[..search.input_cursor].chars().count(),
                    )
                );
                draw_prompt(canvas, panel.prompt, &prompt, self.width);
            }
            self.draw_footer(canvas);
            return Ok(());
        }
        for row in 0..self.viewport() {
            let Some(line_number) = self.visible.line_at(self.top + row) else {
                break;
            };
            let screen_row = row + 1;
            let index = line_number - 1;
            let linked = self.comment_link_line(line_number).is_some();
            let links = linked.then(|| &self.comment_links[&line_number]);
            let search = self
                .mode
                .search()
                .filter(|_| self.external_picker_rows.is_none());
            if let Some(links) = links {
                self.visible_links.extend(links.iter().map(|hit| LinkHit {
                    row: screen_row,
                    ..hit.clone()
                }));
            }
            let chunk = index / CHUNK;
            let offset = index % CHUNK;
            let line = self.cache.get(&chunk).and_then(|rows| rows.get(offset));
            let syntax = self
                .typed_cache
                .get(&chunk)
                .and_then(|rows| rows.row(offset));
            let folded = self.fold_markers.contains(&line_number);
            let width = if folded {
                self.width.saturating_sub(3)
            } else {
                content_width
            };
            let matched = search.filter(|search| {
                !search.query.is_empty()
                    && contains_rotated_match(&search.matches, search.wrap_start, line_number)
            });
            let pulse = self
                .link_flash
                .as_ref()
                .filter(|pulse| pulse.line == line_number && pulse.active(now));
            // Only a row with matches or the pulse needs its character map.
            let write = if matched.is_some() || pulse.is_some() {
                Canvas::text_mapped
            } else {
                Canvas::text
            };
            // Linked rows show their link styling over bat's colours; plain
            // rows use the prepared syntax faces, else bat's colours, else
            // the plain source while highlighting is pending.
            let end = match (links, syntax, line) {
                (Some(links), _, _) => {
                    let raw = self.source_line_text(line_number);
                    let text = line.map_or(raw.trim_end_matches(['\r', '\n']), String::as_str);
                    write(
                        canvas,
                        screen_row,
                        0,
                        &style_link_columns(text, links, 0),
                        width,
                    )
                }
                (None, Some(syntax), _) => {
                    let end = write(canvas, screen_row, 0, self.source_line_bytes(index), width);
                    paint_syntax(canvas, screen_row, end, syntax);
                    end
                }
                (None, None, Some(line)) => write(canvas, screen_row, 0, line, width),
                (None, None, None) => {
                    write(canvas, screen_row, 0, self.source_line_bytes(index), width)
                }
            };
            let selected = line_number == self.point;
            if let Some(search) = matched {
                let ranges = query_ranges(canvas.plain(), &search.query);
                canvas.patch_chars(screen_row, &ranges, match_patch(selected));
            }
            let pulse = pulse.and_then(|pulse| Some((pulse, canvas.pulse_columns(&pulse.needle)?)));
            if folded {
                let column = canvas.text(screen_row, end, " ", 1);
                canvas.text_face(screen_row, column, "…", 1, &FOLD_MARKER);
            }
            let selected_background = selected
                && (highlight_current_line || search.is_some() && self.mark_picker.is_none());
            if selected_background {
                let face = if search.is_some() {
                    &faces::SEARCH_SELECTED_LINE
                } else {
                    &faces::SELECTED_LINE
                };
                canvas.fill_background(screen_row, 0, content_width, face.bg.unwrap());
            }
            if let Some((pulse, (from, to))) = pulse {
                canvas.pulse(
                    screen_row,
                    from,
                    to,
                    pulse.background_rgb(now, selected_background),
                    pulse.strength(now),
                );
            }
            if let Some((hover_row, start, end)) = self.hovered_link {
                if hover_row == screen_row
                    && self
                        .visible_links
                        .iter()
                        .any(|hit| hit.row == hover_row && hit.start == start && hit.end == end)
                {
                    canvas.patch(
                        screen_row,
                        start,
                        end,
                        Patch::background(faces::LINK_HOVER.bg.unwrap()),
                    );
                }
            }
        }
        let panel = PanelRows::after_viewport(1, self.viewport(), self.height);
        if let Some(picker) = self
            .picker
            .as_ref()
            .filter(|_| self.external_picker_rows.is_none())
        {
            let first_row = panel.results;
            let prompt = format!(
                "{SEARCH_PROMPT_STYLE}{}  Imenu: \x1b[0m{}",
                selection_counter(picker.selected, picker.matches.len(), self.outline.len()),
                search_prompt(
                    &picker.query,
                    picker.query[..picker.input_cursor].chars().count()
                )
            );
            draw_prompt(canvas, panel.prompt, &prompt, self.width);
            let list_rows = self.picker_rows();
            let start = first_visible_match(picker.matches.len(), picker.selected, list_rows);
            let matcher = HeadingMatcher::new(&picker.query);
            for row in 0..list_rows {
                let Some(index) = picker.matches.get(start + row) else {
                    draw_result(canvas, first_row + row, "", content_width, false, &[]);
                    continue;
                };
                let symbol = &self.outline[*index];
                let selected = picker.matches.get(picker.selected) == Some(index);
                let plain = format!("{:>5}  {}", symbol.line, symbol.qualified);
                let colored = format!(
                    "{}{:>5}\x1b[0m  {SYMBOL_STYLE}{}\x1b[0m",
                    faces::SEARCH_LINE.ansi,
                    symbol.line,
                    symbol.qualified
                );
                let ranges = matcher.ranges(&plain).unwrap_or_default();
                draw_result(
                    canvas,
                    first_row + row,
                    &colored,
                    content_width,
                    selected,
                    &ranges,
                );
            }
        }
        if let Some(picker) = self
            .mark_picker
            .as_ref()
            .filter(|_| self.external_picker_rows.is_none())
        {
            let first_row = panel.results;
            let count = picker.matches.len();
            let prompt = format!(
                "{SEARCH_PROMPT_STYLE}{}  Marks: \x1b[0m{}",
                selection_counter(picker.selected, count, self.marks.len()),
                search_prompt(
                    &picker.query,
                    picker.query[..picker.input_cursor].chars().count()
                )
            );
            draw_prompt(canvas, panel.prompt, &prompt, self.width);
            let rows = self.picker_rows();
            let first = first_visible_match(count, picker.selected, rows);
            let matcher = HeadingMatcher::new(&picker.query);
            for (row, &index) in picker.matches[first..].iter().take(rows).enumerate() {
                let mark = self.marks[index];
                // "{:>5}  " puts the text at column 7; the result marker
                // adds two more cells before it.
                let (mut line, hits) = self.list_source_line(mark.line, 7, first_row + row, 2);
                self.visible_links.extend(hits);
                if line.trim().is_empty() {
                    line = "⟨blank line⟩".to_owned();
                }
                let plain = format!("{:>5}  {}", mark.line, strip_ansi(&line));
                let colored = format!("{}{:>5}\x1b[0m  {line}", faces::SEARCH_LINE.ansi, mark.line);
                let ranges = matcher.ranges(&plain).unwrap_or_default();
                draw_result(
                    canvas,
                    first_row + row,
                    &colored,
                    content_width,
                    first + row == picker.selected,
                    &ranges,
                );
            }
            for row in count.saturating_sub(first).min(rows)..rows {
                draw_result(canvas, first_row + row, "", content_width, false, &[]);
            }
        }
        if let Some(search) = self
            .mode
            .search()
            .filter(|_| self.external_picker_rows.is_none())
        {
            let first_row = panel.results;
            let count = search.matches.len();
            let prompt = format!(
                "{SEARCH_PROMPT_STYLE}{}  Isearch {}: \x1b[0m{}",
                selection_counter(search.selected, count, self.total),
                if search.reverse { "←" } else { "→" },
                search_prompt(
                    &search.query,
                    search.query[..search.input_cursor].chars().count()
                )
            );
            draw_prompt(canvas, panel.prompt, &prompt, self.width);
            let rows = self.picker_rows();
            let first = first_visible_match(count, search.selected, rows);
            for (row, &line) in search.matches[first..].iter().take(rows).enumerate() {
                // The line indicator and its separator fill the digits plus
                // two cells; the result marker adds two more before them.
                let origin = self.total.max(1).ilog10() as usize + 3;
                let (text, hits) = self.list_source_line(line, origin, first_row + row, 2);
                self.visible_links.extend(hits);
                let selected = first + row == search.selected;
                let screen_row = first_row + row;
                let indicator = line_indicator(
                    line,
                    self.total,
                    if search.reverse {
                        line > search.anchor_line
                    } else {
                        line < search.anchor_line
                    },
                );
                draw_line_result(
                    canvas,
                    screen_row,
                    &indicator,
                    &text,
                    &search.query,
                    content_width,
                    selected,
                );
            }
            for row in count.saturating_sub(first).min(rows)..rows {
                draw_result(canvas, first_row + row, "", content_width, false, &[]);
            }
        }
        self.draw_footer(canvas);
        Ok(())
    }

    fn draw_footer(&self, canvas: &mut Canvas) {
        let footer = super::modeline(self, self.width);
        let (_, _, body_start, viewport) = self.panel_geometry();
        canvas.text(body_start + viewport, 0, &footer, self.width);
    }

    /// Line `index` of the source, without its line ending.
    fn source_line_bytes(&self, index: usize) -> &str {
        let start = self.line_starts[index];
        let end = self
            .line_starts
            .get(index + 1)
            .copied()
            .unwrap_or(self.source.len());
        std::str::from_utf8(&self.source[start..end]).unwrap_or("")
    }
}

/// Symbol names in the outline and imenu.
const SYMBOL_STYLE: &str = "\x1b[38;2;82;174;223m";

/// The ellipsis after a folded definition's first line.
const FOLD_MARKER: FaceSpec = FaceSpec {
    fg: Some([110, 112, 118]),
    bg: None,
    attrs: 0,
    ansi: "\x1b[38;2;110;112;118m",
};

/// Colour columns `..end` of `row`, already holding the row's plain ASCII
/// text, from the prepared syntax runs.
fn paint_syntax(canvas: &mut Canvas, row: usize, end: usize, syntax: SyntaxRow<'_>) {
    for run in syntax.runs {
        let from = run.start as usize;
        let to = (run.end as usize).min(end);
        if from >= to {
            continue;
        }
        let Some(face) = syntax.faces.get(usize::from(run.face)) else {
            continue;
        };
        let color = |canvas: &mut Canvas, id: u16| match id {
            // Colour 0 is the terminal default; the others are the chunk's.
            0 | ov_render::Face::DEFAULT_COLOR => canvas::DEFAULT_COLOR,
            _ => syntax
                .colors
                .get(usize::from(id))
                .map_or(canvas::DEFAULT_COLOR, |rgb| canvas.palette.rgb(*rgb)),
        };
        let style = Style {
            fg: color(canvas, face.fg),
            bg: color(canvas, face.bg),
            attrs: face.attrs,
        };
        canvas.set_style(row, from, to, style);
    }
}

impl super::ModelineData for SourceView {
    fn modeline_mode(&self) -> &'static MajorMode {
        self.major_mode
    }

    fn modeline_path(&self) -> &str {
        &self.path_label
    }
}

impl super::PositionData for SourceView {
    fn position_path(&self) -> &Path {
        &self.path
    }

    fn position_key(&self) -> (bool, usize) {
        if self.tree_only() {
            (true, self.tree_selected)
        } else {
            (false, self.point)
        }
    }

    fn position_label(&self) -> String {
        if self.tree_only() {
            format!(
                "{}/{}",
                if self.outline.is_empty() {
                    0
                } else {
                    self.tree_selected + 1
                },
                self.outline.len()
            )
        } else {
            format!("{}/{}", self.point, self.total)
        }
    }

    fn modified_label(&self) -> Option<&str> {
        self.modified_label.as_deref()
    }

    fn link_pulse_line(&self) -> Option<usize> {
        self.link_flash.as_ref().map(|pulse| pulse.line)
    }
}

impl SourceView {
    pub(super) fn position_notice_allowed(&self) -> bool {
        self.search().is_none()
            && self.tree_search().is_none()
            && self.picker.is_none()
            && self.mark_picker.is_none()
    }
}

impl buffer::StyledRows for SourceView {
    fn visible_rows_styled(&mut self) -> bool {
        self.poll();
        if !self.highlighting {
            // Suspended, or the worker could not start: rows stay plain.
            return true;
        }
        self.request_visible();
        self.first_viewport_ready()
    }
}

impl buffer::PickerPanel for SourceView {
    fn set_picker(&mut self, picker: Option<buffer::PickerRows>) {
        self.set_external_picker_rows(picker.map(|picker| picker.rows));
        self.current_line_highlight.in_picker = picker.is_some_and(|picker| picker.current_line);
    }
}

impl buffer::Fit for SourceView {
    fn fitted(&self) -> (usize, usize) {
        (self.width, self.height)
    }

    fn fit(&mut self, width: usize, height: usize) {
        if (self.width, self.height) != (width, height) {
            self.resize(width, height);
        }
    }
}

impl buffer::LandOnMark for SourceView {
    fn land_on_mark(&mut self, mark: &FileMark) -> bool {
        self.restore_external_mark(mark.source_mark());
        true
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

#[cfg(test)]
mod tests {
    use super::*;
    use ov_render::StyledCell;

    #[test]
    fn a_failed_full_pass_reports_once_and_goes_quiet() {
        let source: String = (0..1000).map(|i| format!("fn f{i}() {{}}\n")).collect();
        let (request_tx, request_rx) = mpsc::channel();
        let (result_tx, result_rx) = mpsc::channel();
        let setup = WorkerSetup {
            source: Arc::new(source.into_bytes()),
            path: PathBuf::from("many.rs"),
            total: 1000,
            delta_rows: None,
            full_eligible: true,
            typed_eligible: true,
            syntax: None,
        };
        request_tx.send(Request { chunks: vec![0] }).unwrap();
        let worker = thread::spawn(move || {
            highlight::FAIL_AT_CHUNK.with(|chunk| chunk.set(Some(3)));
            highlight_worker(setup, request_rx, result_tx);
        });
        let mut messages = 0;
        let mut complete = None;
        while complete.is_none() {
            match result_rx.recv_timeout(Duration::from_secs(20)).unwrap() {
                HighlightResult::Chunk { .. } => messages += 1,
                HighlightResult::FullComplete(result) => complete = Some(result),
            }
            assert!(messages < 20, "the worker keeps resending a failed chunk");
        }
        assert!(complete.unwrap().is_err());
        // Nothing more arrives until the view asks again.
        assert!(result_rx.recv_timeout(Duration::from_millis(200)).is_err());
        request_tx.send(Request { chunks: vec![6, 1] }).unwrap();
        let mut answered = Vec::new();
        while answered.len() < 2 {
            if let HighlightResult::Chunk { chunk, .. } =
                result_rx.recv_timeout(Duration::from_secs(20)).unwrap()
            {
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
        };
        let mut view = SourceView::open(&link, 80, 12).unwrap();
        let (tx, rx) = mpsc::channel();
        view.result = rx;
        for chunk in 0..MAX_RESULTS_PER_POLL * 2 + 1 {
            tx.send(HighlightResult::Chunk {
                chunk,
                rows: Ok(vec![String::new()]),
                typed: None,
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
        let (result_tx, result_rx) = mpsc::channel();
        let setup = WorkerSetup {
            source: Arc::new(source.clone().into_bytes()),
            path: PathBuf::from("many.rs"),
            total: 1000,
            delta_rows: None,
            full_eligible: true,
            typed_eligible: true,
            syntax: None,
        };
        request_tx.send(Request { chunks: vec![6] }).unwrap();
        let worker = thread::spawn(move || highlight_worker(setup, request_rx, result_tx));
        let mut rows = HashMap::new();
        loop {
            match result_rx.recv_timeout(Duration::from_secs(20)).unwrap() {
                HighlightResult::Chunk {
                    chunk,
                    rows: got,
                    typed,
                } => {
                    assert!(typed.is_some());
                    rows.insert(chunk, got.unwrap());
                }
                HighlightResult::FullComplete(result) => {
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
        let all: Vec<_> = (0..8).flat_map(|chunk| rows[&chunk].clone()).collect();
        assert_eq!(all, expected);
        drop(request_tx);
        worker.join().unwrap();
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
        };
        let mut view = SourceView::open(&link, 80, 12).unwrap();
        let (tx, rx) = mpsc::channel();
        view.result = rx;
        view.pending.clear();
        tx.send(HighlightResult::Chunk {
            chunk: 5,
            rows: Ok(vec!["\x1b[38;2;1;2;3mx640 = 640\x1b[0m".to_owned()]),
            typed: None,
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
        };
        let mut view = SourceView::open(&link, 80, 12).unwrap();
        let (tx, rx) = mpsc::channel();
        view.result = rx;
        view.pending.insert(0);
        tx.send(HighlightResult::Chunk {
            chunk: 0,
            rows: Err("Syntax highlighting failed".to_owned()),
            typed: None,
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
            vec!["\x1b[38;2;125;200;125mlet sample = 42;\x1b[0m".to_owned()],
        );
        let mut frame = Canvas::new(200, 60);
        view.draw(&mut frame).unwrap();
        let cached = frame.ansi();
        assert!(cached.contains("\x1b[38;2;125;200;125mlet sample = 42;"));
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
        };
        let mut view = SourceView::open(&link, 40, 12).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while !view.typed_cache.contains_key(&0) && Instant::now() < deadline {
            view.poll();
            std::thread::sleep(Duration::from_millis(1));
        }
        let row = view
            .typed_cache
            .get(&0)
            .and_then(|chunk| chunk.row(0))
            .unwrap();
        let mut expected = Canvas::new(40, 1);
        let end = expected.text(0, 0, "let answer = 42;", 39);
        paint_syntax(&mut expected, 0, end, row);
        let mut frame = Canvas::new(40, 12);
        view.draw(&mut frame).unwrap();
        assert_eq!(frame.row_ansi(1), expected.row_ansi(0));
        assert!(frame.row(1)[0].fg != canvas::DEFAULT_COLOR);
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
        };
        let mut view = SourceView::open(&link, 80, 20).unwrap();
        view.cache.clear();
        let mut frame = Canvas::new(200, 60);
        view.draw(&mut frame).unwrap();
        assert!(frame.ansi().contains("sample-0"));
        let deadline = Instant::now() + Duration::from_secs(5);
        while !view.fully_cached && Instant::now() < deadline {
            view.poll();
            std::thread::yield_now();
        }
        assert!(view.fully_cached, "full Elisp syntax cache did not arrive");
        assert_eq!(view.cache.len(), 300usize.div_ceil(CHUNK));
        view.resize(60, 20);
        assert!(view.fully_cached, "a resize keeps the full cache");
        assert!(!view.full_pending);
        assert_eq!(view.cache.len(), 300usize.div_ceil(CHUNK));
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
        };
        let mut view = SourceView::open(&link, 80, 20).unwrap();
        let mut frame = Canvas::new(200, 60);
        view.draw(&mut frame).unwrap();
        assert!(frame.ansi().contains("sample_"));
        let deadline = Instant::now() + Duration::from_secs(5);
        while !view.fully_cached && Instant::now() < deadline {
            view.poll();
            std::thread::yield_now();
        }
        assert!(view.fully_cached, "full Rust syntax cache did not arrive");
        assert_eq!(view.cache.len(), 300usize.div_ceil(CHUNK));
        assert!(view.colored_source_line(290).contains("\x1b["));
        std::fs::remove_file(path).unwrap();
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
        };
        let mut view = SourceView::open(&link, 80, 20).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !(view.fully_cached && view.outline_ready) && Instant::now() < deadline {
            view.poll();
            std::thread::yield_now();
        }
        assert!(view.fully_cached);
        view.handle(Event::Resize(54, 20));
        view.handle(Event::Resize(120, 30));
        assert!(view.fully_cached);
        assert_eq!(view.cache.len(), 300usize.div_ceil(CHUNK));
        assert!(!view.waiting());
        assert!(view.first_viewport_has_syntax_color());

        view.handle(Event::Key(KeyEvent::new(
            KeyCode::Char('t'),
            KeyModifiers::NONE,
        )));
        assert!(view.tree_only());
        // Rows the contents need went missing while the tree was open.
        view.cache.clear();
        view.fully_cached = false;
        view.handle(Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)));
        assert!(!view.tree_only());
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
        };
        let mut view = SourceView::open(&link, 80, 12).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while !view.outline_ready && Instant::now() < deadline {
            view.poll();
            std::thread::yield_now();
        }
        assert!(view.outline_ready);
        let now = Instant::now();
        let at = |millis| now + Duration::from_millis(millis);
        let header = |view: &mut SourceView, at: Instant| {
            view.with_header(|header, view| header.refresh(view, at))
        };
        assert!(header(&mut view, now));
        assert!(view.header.segments()[0].2.contains("alpha"));

        // Not scrolling fast: point leaves alpha for beta, whose heading is
        // on screen, and the header follows at once.
        view.go_to(84);
        assert!(header(&mut view, at(10)));
        assert!(view.header.segments().is_empty());
        view.go_to(120); // beta's heading has moved off screen.
        assert!(header(&mut view, at(20)));
        assert!(view.header.segments()[0].2.contains("beta"));
        // Point stays in beta and its heading scrolls into view, slowly:
        // shown at once too.
        view.go_to(86);
        assert!(header(&mut view, at(30)));
        assert!(view.header.segments().is_empty());

        // Scrolling fast: the shrinking breadcrumb is held for the hold,
        // then follows point.
        view.go_to(120);
        assert!(header(&mut view, at(40)));
        view.header.note_pace(Some(at(10_000)));
        view.go_to(86);
        assert!(!header(&mut view, at(50)));
        assert!(view.header.segments()[0].2.contains("beta"));
        assert_eq!(view.header.due(), Some(at(50) + HEADER_HOLD));
        assert!(!header(&mut view, at(49) + HEADER_HOLD));
        assert!(header(&mut view, at(50) + HEADER_HOLD));
        assert!(view.header.segments().is_empty());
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
        };
        let mut view = SourceView::open(&link, 80, 12).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while !view.cache.contains_key(&0) && Instant::now() < deadline {
            view.poll();
            std::thread::yield_now();
        }
        assert_eq!(view.cache.get(&0).map(Vec::len), Some(3));
        let mut frame = Canvas::new(200, 60);
        view.draw(&mut frame).unwrap();
        let frame = frame.ansi();
        assert!(!frame.contains('\t'));
        assert!(!frame.contains('\r'));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn imenu_header_shows_only_scrolled_off_symbols() {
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
        };
        let mut view = SourceView::open(&link, 80, 12).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !view.outline_ready && Instant::now() < deadline {
            view.poll();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(view.outline_ready);
        assert!(view.header_segments(Instant::now()).is_empty());
        view.go_to(30);
        assert_eq!(
            view.header_segments(Instant::now())[0].2,
            "fn long_function"
        );
        view.go_to(1);
        assert!(view.header_segments(Instant::now()).is_empty());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn g_m_opens_the_file_mark_picker_and_r_leaves_it_to_the_global_one() {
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
        };
        let mut view = SourceView::open(&link, 80, 16).unwrap();
        // No marks yet: nothing opens.
        assert!(!view.open_file_mark_picker());
        assert_eq!(view.input_mode(), None);
        view.go_to(40);
        view.push_mark(SourceMark {
            line: 5,
            screen_offset: 0,
        });
        // A plain `r` reaching the view no longer opens the file picker; the
        // loop opens the global picker for it.
        view.handle(Event::Key(KeyEvent::new(
            KeyCode::Char('r'),
            KeyModifiers::NONE,
        )));
        assert!(view.mark_picker.is_none());
        assert!(view.accepts_global_mark_keys());
        // `g m` opens the file's own picker, which previews its mark.
        assert!(view.open_file_mark_picker());
        assert_eq!(
            view.input_mode(),
            Some(super::super::keymap::Mode::MarkSearch)
        );
        assert!(!view.accepts_global_mark_keys());
        assert_eq!(view.mark_picker.as_ref().unwrap().matches, vec![0]);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn accepting_a_file_mark_clears_a_stale_echo_message() {
        let path = std::env::temp_dir().join(format!("ov-stale-echo-{}.rs", std::process::id()));
        let contents = (1..=60)
            .map(|line| format!("// line {line}\n"))
            .collect::<String>();
        std::fs::write(&path, contents).unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: Some(5),
            search: None,
        };
        let mut view = SourceView::open(&link, 80, 16).unwrap();
        view.set_echo_message("No marks in this file".to_owned());
        view.push_mark(SourceMark {
            line: 5,
            screen_offset: 0,
        });
        assert!(view.open_file_mark_picker());
        view.handle(Event::Key(KeyEvent::new(
            KeyCode::Enter,
            KeyModifiers::NONE,
        )));
        assert_eq!(view.echo_message(), None);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn g_m_previews_a_far_mark_with_the_current_line_once_it_is_coloured() {
        use super::buffer::{hold_for_styling, StyledRows};
        // Past the whole-file pass, so rows far down are highlighted only
        // when asked for.
        let contents = (1..=40_000)
            .map(|line| format!("fn item_{line}() -> usize {{ {line} }}\n"))
            .collect::<String>();
        let (mut view, path) = open_ready("file-marks-far", "rs", &contents, Some(1));
        let deadline = Instant::now() + Duration::from_secs(10);
        while !view.first_viewport_ready() {
            assert!(
                Instant::now() < deadline,
                "the first rows were not highlighted"
            );
            view.poll();
            std::thread::sleep(Duration::from_millis(1));
        }
        view.push_mark(SourceMark {
            line: 1,
            screen_offset: 0,
        });
        view.push_mark(SourceMark {
            line: 39_000,
            screen_offset: 3,
        });
        assert!(view.open_file_mark_picker());
        assert!(view.previewing());
        assert_eq!(
            view.current_line_highlight.in_picker,
            PreviewOptions::FILE_MARKS.current_line
        );
        // The picker moved to the far mark in place; the frame is held until
        // its rows are coloured, never drawn plain.
        view.restore_external_mark(SourceMark {
            line: 39_000,
            screen_offset: 3,
        });
        let mut since = None;
        let now = Instant::now();
        assert!(hold_for_styling(&mut view, &mut since, now));
        while !view.visible_rows_styled() {
            assert!(Instant::now() < deadline + Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(1));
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
    fn source_mark_picker_routes_wheel_by_pane_and_follows_display_order() {
        let path = std::env::temp_dir().join(format!("ov-mark-wheel-{}.rs", std::process::id()));
        let contents = (1..=60)
            .map(|line| format!("// line {line}\n"))
            .collect::<String>();
        std::fs::write(&path, contents).unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: Some(5),
            search: None,
        };
        let mut view = SourceView::open(&link, 80, 16).unwrap();
        view.marks = vec![
            SourceMark {
                line: 30,
                screen_offset: 0,
            },
            SourceMark {
                line: 5,
                screen_offset: 0,
            },
            SourceMark {
                line: 20,
                screen_offset: 0,
            },
        ];
        assert!(view.open_file_mark_picker());
        assert_eq!(view.mark_picker.as_ref().unwrap().selected, 0);
        assert_eq!(view.mark_picker.as_ref().unwrap().matches, vec![1, 2, 0]);
        let mouse = |row, kind| {
            Event::Mouse(MouseEvent {
                kind,
                column: 0,
                row,
                modifiers: KeyModifiers::NONE,
            })
        };
        let point = view.point;
        view.handle(mouse(2, MouseEventKind::ScrollDown));
        assert_eq!(view.mark_picker.as_ref().unwrap().selected, 0);
        assert_eq!(view.point, point + 1);
        let result_row = PanelRows::after_viewport(1, view.viewport(), view.height).results as u16;
        view.handle(mouse(result_row, MouseEventKind::ScrollDown));
        assert_eq!(view.mark_picker.as_ref().unwrap().selected, 1);
        assert_eq!(view.point, 20);
        view.handle(mouse(result_row, MouseEventKind::ScrollUp));
        assert_eq!(view.mark_picker.as_ref().unwrap().selected, 0);
        assert_eq!(view.point, 5);
        // Up and Down move the menu selection, not point in the source.
        let key = |code| Event::Key(KeyEvent::new(code, KeyModifiers::NONE));
        view.handle(key(KeyCode::Down));
        assert_eq!(view.mark_picker.as_ref().unwrap().selected, 1);
        assert_eq!(view.point, 20);
        view.handle(key(KeyCode::Down));
        assert_eq!(view.mark_picker.as_ref().unwrap().selected, 2);
        assert_eq!(view.point, 30);
        view.handle(key(KeyCode::Up));
        assert_eq!(view.mark_picker.as_ref().unwrap().selected, 1);
        assert_eq!(view.point, 20);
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
            };
            let mut view = SourceView::open(&link, 80, 10).unwrap();
            let deadline = Instant::now() + Duration::from_secs(2);
            while !view.outline_ready && Instant::now() < deadline {
                view.poll();
                std::thread::yield_now();
            }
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
            view.widen();
            assert_eq!(view.visible.len, full, "{extension}");
            std::fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn source_keys_fold_zoom_and_widen_without_requesting_hidden_chunks() {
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
        };
        let mut view = SourceView::open(&link, 80, 10).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while !view.outline_ready && Instant::now() < deadline {
            view.poll();
            std::thread::yield_now();
        }
        assert!(view.outline_ready);
        let key = |code| Event::Key(KeyEvent::new(code, KeyModifiers::NONE));
        view.handle(key(KeyCode::Enter));
        assert!(view.folded.contains(&0));
        assert_eq!(view.visible.line_at(1), Some(303));
        assert!(
            !view.pending.contains(&1),
            "hidden middle chunk was requested"
        );
        view.handle(key(KeyCode::Enter));
        assert!(view.folded.is_empty());
        view.handle(key(KeyCode::Char('z')));
        assert_eq!(view.zoom, Some(0));
        assert_eq!(view.visible.line_at(view.visible.len - 1), Some(302));
        view.handle(key(KeyCode::Char('G')));
        assert_eq!(view.point, 302);
        view.handle(key(KeyCode::Char('g')));
        assert_eq!(view.point, 1);
        view.handle(key(KeyCode::Char('w')));
        assert_eq!(view.zoom, None);
        assert_eq!(view.visible.line_at(view.visible.len - 1), Some(303));
        view.handle(key(KeyCode::Char('t')));
        view.handle(key(KeyCode::Char('z')));
        assert!(!view.tree_only());
        assert_eq!(view.zoom, Some(0));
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
        assert!(super::super::strip_ansi(&rows[0])
            .trim_start()
            .starts_with("let line_129"));
        assert!(super::super::strip_ansi(&rows[127]).contains("line_256"));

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
        };
        let mut view = SourceView::open(&link, 80, 24).unwrap();
        assert_eq!(view.point, 200);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while view.waiting() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
            view.poll();
        }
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
        };
        assert_eq!(SourceView::open(&link, 80, 24).unwrap().point, 2);
        std::fs::remove_file(path).unwrap();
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
        };
        let mut view = SourceView::open(&link, 80, 24).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !view.outline_ready && Instant::now() < deadline {
            view.poll();
            std::thread::yield_now();
        }
        assert!(view.outline_ready);
        (view, path)
    }

    fn key(view: &mut SourceView, code: KeyCode, modifiers: KeyModifiers) {
        view.handle(Event::Key(KeyEvent::new(code, modifiers)));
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
    fn click_columns_count_characters_through_tabs() {
        assert_eq!(char_column_at("\tlet x", 3), 1);
        assert_eq!(char_column_at("\tlet x", 8), 2);
        assert_eq!(char_column_at("\tlet x", 12), 6);
        assert_eq!(char_column_at("\tlet x", 40), 7);
        let (mut view, path) =
            open_ready("tab-column", "rs", "fn a() {\n\tlet value = 1;\n}\n", None);
        view.handle(Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 12,
            row: 2,
            modifiers: KeyModifiers::NONE,
        }));
        assert_eq!(view.point, 2);
        // Display column 12 is the `v` of `value`, the sixth character.
        assert_eq!(view.editor_column(), 6);
        assert_eq!(view.xref_context().2, Some(6));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn tree_click_on_the_modeline_row_selects_nothing() {
        let source: String = (0..60).map(|i| format!("fn f{i}() {{}}\n")).collect();
        let (mut view, path) = open_ready("tree-modeline-click", "rs", &source, None);
        key(&mut view, KeyCode::Char('t'), KeyModifiers::NONE);
        assert!(view.tree_only());
        let selected = view.tree_selected;
        let modeline = view.tree_rows() + 1;
        view.handle(Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 4,
            row: modeline as u16,
            modifiers: KeyModifiers::NONE,
        }));
        assert_eq!(view.tree_selected, selected);
        view.handle(Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 4,
            row: 3,
            modifiers: KeyModifiers::NONE,
        }));
        assert_eq!(view.tree_selected, view.tree_top + 2);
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
        assert_eq!(view.outline[view.tree_selected].label, "fn outer");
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
        };
        let mut view = SourceView::open(&link, 80, 24).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while view.outline.is_empty() && std::time::Instant::now() < deadline {
            view.poll();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(view
            .outline
            .iter()
            .any(|symbol| symbol.depth > 0 && symbol.label.contains("run")));
        view.handle(Event::Key(crossterm::event::KeyEvent::new(
            KeyCode::Char('t'),
            KeyModifiers::ALT,
        )));
        for c in "api run".chars() {
            view.handle(Event::Key(crossterm::event::KeyEvent::new(
                KeyCode::Char(c),
                KeyModifiers::NONE,
            )));
        }
        assert_eq!(view.picker.as_ref().unwrap().matches.len(), 1);
        assert_eq!(view.point, 3);
        view.handle(Event::Key(crossterm::event::KeyEvent::new(
            KeyCode::Esc,
            KeyModifiers::NONE,
        )));
        assert_eq!(view.point, 4);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn source_marks_support_back_and_searchable_ring_preview() {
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
        };
        let mut view = SourceView::open(&link, 80, 12).unwrap();
        let key = |code| Event::Key(crossterm::event::KeyEvent::new(code, KeyModifiers::NONE));
        view.handle(key(KeyCode::Char('g')));
        view.handle(key(KeyCode::Char('G')));
        assert_eq!(
            view.marks.iter().map(|mark| mark.line).collect::<Vec<_>>(),
            vec![10, 1]
        );
        assert!(view.open_file_mark_picker());
        assert_eq!(view.point, 1);
        for ch in "item_10".chars() {
            view.handle(key(KeyCode::Char(ch)));
        }
        assert_eq!(view.mark_picker.as_ref().unwrap().matches, vec![0]);
        assert_eq!(view.point, 10);
        let deadline = Instant::now() + Duration::from_secs(5);
        while view.waiting() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
            view.poll();
        }
        assert!(
            view.colored_source_line(10).contains("\x1b[38;2;"),
            "mark results should reuse bat syntax colors"
        );
        let mut frame = Canvas::new(200, 60);
        view.draw(&mut frame).unwrap();
        assert!(frame.ansi().contains("item_10"));
        view.handle(key(KeyCode::Esc));
        assert_eq!(view.point, 40);
        assert!(view.open_file_mark_picker());
        for ch in "item_10".chars() {
            view.handle(key(KeyCode::Char(ch)));
        }
        view.handle(key(KeyCode::Enter));
        assert_eq!(view.point, 10);
        assert_eq!(
            view.marks.iter().map(|mark| mark.line).collect::<Vec<_>>(),
            vec![1, 10]
        );
        let marks = view.take_marks();
        let mut reopened = SourceView::open(&link, 80, 12).unwrap();
        reopened.restore_marks(marks);
        assert!(reopened.open_file_mark_picker());
        assert_eq!(reopened.mark_picker.as_ref().unwrap().matches.len(), 2);
        reopened.handle(key(KeyCode::Esc));
        view = reopened;
        view.handle(key(KeyCode::Char('b')));
        assert_eq!(view.point, 10);
        assert_eq!(view.link_flash.as_ref().map(|pulse| pulse.line), Some(10));
        view.handle(key(KeyCode::Char('b')));
        assert_eq!(view.point, 1);
        assert_eq!(view.link_flash.as_ref().map(|pulse| pulse.line), Some(1));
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
        assert_eq!(view.point, 1);
        view.record_link_origin();
        view.go_to(2);
        view.record_link_landing();
        view.go_to(3);
        view.handle(key());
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
        };
        let mut view = SourceView::open(&link, 80, 12).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while view.outline.is_empty() && std::time::Instant::now() < deadline {
            view.poll();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        view.handle(Event::Key(crossterm::event::KeyEvent::new(
            KeyCode::Char('t'),
            KeyModifiers::ALT,
        )));
        view.handle(Event::Key(crossterm::event::KeyEvent::new(
            KeyCode::Enter,
            KeyModifiers::NONE,
        )));
        assert_eq!(view.point, 2);
        assert_eq!(view.marks.last().unwrap().line, 1);
        view.handle(Event::Mouse(crossterm::event::MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 1,
            row: 3,
            modifiers: KeyModifiers::NONE,
        }));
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
        };
        let mut view = SourceView::open(&link, 80, 12).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !view.outline_ready && Instant::now() < deadline {
            view.poll();
            std::thread::sleep(Duration::from_millis(5));
        }
        view.handle(Event::Key(crossterm::event::KeyEvent::new(
            KeyCode::Char('t'),
            KeyModifiers::ALT,
        )));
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
        assert_eq!(view.picker.as_ref().unwrap().selected, 1);
        assert_eq!(view.point, 2);
        let first_result =
            PanelRows::after_viewport(1, view.viewport(), view.height).results as u16;
        view.handle(mouse(MouseEventKind::Down(MouseButton::Left), first_result));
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
        };
        let mut view = SourceView::open(&link, 80, 12).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !view.outline_ready && Instant::now() < deadline {
            view.poll();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(view.outline_ready);
        let key = |code| Event::Key(crossterm::event::KeyEvent::new(code, KeyModifiers::NONE));
        view.handle(key(KeyCode::Char('t')));
        assert!(view.tree_only());
        let mut frame = Canvas::new(200, 60);
        view.draw(&mut frame).unwrap();
        let frame = frame.ansi();
        assert!(frame.contains("fn first"));
        assert!(frame.contains("fn second"));
        view.handle(Event::Mouse(crossterm::event::MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 0,
            row: 2,
            modifiers: KeyModifiers::NONE,
        }));
        view.handle(key(KeyCode::Enter));
        assert!(!view.tree_only());
        assert_eq!(view.point, 3);
        assert_eq!(view.marks.last().unwrap().line, 2);
        view.handle(key(KeyCode::Char('t')));
        view.handle(key(KeyCode::Esc));
        assert!(!view.tree_only());
        assert_eq!(view.point, 3);
        view.handle(key(KeyCode::Char('t')));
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
        for ch in "inner".chars() {
            view.handle(key(KeyCode::Char(ch)));
        }
        let mut frame = Canvas::new(200, 60);
        view.draw(&mut frame).unwrap();
        assert!(frame.ansi().contains("\x1b[48;2;139;0;0m"));
        view.handle(key(KeyCode::Esc));
        assert!(!view.handle(Event::Key(KeyEvent::new(
            KeyCode::Char('g'),
            KeyModifiers::CONTROL,
        ))));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn mark_picker_highlights_distant_source_lines_asynchronously() {
        let path = std::env::temp_dir()
            .join(format!("ov-source-mark-colors-{}", std::process::id()))
            .with_extension("rs");
        let source = (1..=300)
            .map(|line| format!("let item_{line} = {line};\n"))
            .collect::<String>();
        std::fs::write(&path, source).unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: Some(150),
            search: None,
        };
        let mut view = SourceView::open(&link, 80, 12).unwrap();
        let key = |code| Event::Key(crossterm::event::KeyEvent::new(code, KeyModifiers::NONE));
        view.handle(key(KeyCode::Char('g')));
        view.handle(key(KeyCode::Char('G')));
        assert!(view.open_file_mark_picker());
        let deadline = Instant::now() + Duration::from_secs(5);
        while view.waiting() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
            view.poll();
        }
        assert!(
            view.cache.contains_key(&1),
            "distant mark chunk should load"
        );
        assert!(view.colored_source_line(150).contains("\x1b[38;2;"));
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
        };
        let mut view = SourceView::open(&link, 80, 12).unwrap();
        let key = |code, modifiers| Event::Key(crossterm::event::KeyEvent::new(code, modifiers));
        view.handle(key(KeyCode::Char('s'), KeyModifiers::CONTROL));
        assert_eq!(view.picker_rows(), 4);
        assert!(view.search().unwrap().matches.is_empty());
        for ch in "item_20".chars() {
            view.handle(key(KeyCode::Char(ch), KeyModifiers::NONE));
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
        }
        assert_eq!(view.picker_rows(), 4);
        assert_eq!(
            view.point, 10,
            "clearing isearch restores its starting point"
        );
        for ch in "item_20".chars() {
            view.handle(key(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        view.handle(key(KeyCode::Enter, KeyModifiers::NONE));
        assert!(view.search().is_none());
        assert_eq!(view.marks.last().unwrap().line, 10);
        view.handle(key(KeyCode::Char('r'), KeyModifiers::CONTROL));
        for ch in "item_30".chars() {
            view.handle(key(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        assert_eq!(view.point, 30);
        view.handle(key(KeyCode::Char('g'), KeyModifiers::CONTROL));
        assert!(view.search().is_none());
        assert_eq!(view.point, 20);
        std::fs::remove_file(path).unwrap();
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
        };
        let mut view = SourceView::open(&link, 80, 24).unwrap();
        view.start_search(false);
        view.search_mut().unwrap().query = "needle".to_owned();
        view.refresh_search();
        assert_eq!(view.search().unwrap().matches, [3, 4, 5, 2]);
        for _ in 0..3 {
            view.step_search(1, false);
        }
        assert_eq!(view.point, 2);
        assert_eq!(view.search().unwrap().matches, [2, 3, 4, 5]);
        assert_eq!(view.search().unwrap().wrap_start, 4);
        view.step_search(1, false);
        assert_eq!(view.point, 3);
        view.switch_search_direction(true);
        assert_eq!(view.search().unwrap().matches, [2, 3, 4, 5]);
        assert_eq!(view.point, 3);
        std::fs::remove_file(path).unwrap();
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
        };
        let mut view = SourceView::open(&link, 80, 24).unwrap();
        let key = |code| Event::Key(KeyEvent::new(code, KeyModifiers::NONE));
        view.handle(key(KeyCode::Down));
        assert_eq!(view.point, 2);
        view.handle(key(KeyCode::Up));
        assert_eq!(view.point, 1);
        view.handle(Event::Key(KeyEvent::new(
            KeyCode::Char('s'),
            KeyModifiers::CONTROL,
        )));
        for ch in "target".chars() {
            view.handle(key(KeyCode::Char(ch)));
        }
        assert_eq!(view.point, 2);
        view.handle(key(KeyCode::Enter));
        assert!(view.search().is_none());
        view.handle(key(KeyCode::Down));
        assert_eq!(view.point, 3);
        view.handle(key(KeyCode::Up));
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
        };
        let view = SourceView::open(&link, 80, 24).unwrap();
        (path, view)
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
            assert_eq!((view.point, view.top), (press + 1, 0), "press {press}");
        }
        // At the bottom edge each press scrolls one line.
        for press in 1..=3 {
            view.handle(key(KeyCode::Down));
            assert_eq!(view.point, rows + press);
            assert_eq!(view.top, press);
            assert_eq!(view.visible_row() - view.top, rows - 1);
        }
        // Up walks back to the top edge without scrolling, then scrolls.
        for _ in 1..rows {
            view.handle(key(KeyCode::Up));
            assert_eq!(view.top, 3);
        }
        assert_eq!(view.visible_row(), view.top);
        view.handle(key(KeyCode::Up));
        assert_eq!((view.point, view.top), (3, 2));
        // The drawn rows start at the top line and point is on screen.
        let mut canvas = Canvas::default();
        canvas.begin_frame(80, 24);
        view.draw(&mut canvas).unwrap();
        assert_eq!(canvas.row_text(1).trim_end(), "// line 3");
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn source_page_keys_move_point_and_wheel_keeps_it_on_screen() {
        let (path, mut view) = numbered_source_view("point-page", 200);
        let key = |code| Event::Key(KeyEvent::new(code, KeyModifiers::NONE));
        let rows = view.viewport();
        let half = half_page(rows);
        view.handle(key(KeyCode::PageDown));
        assert_eq!((view.point, view.top), (1 + half, 0));
        view.handle(key(KeyCode::PageDown));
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
        view.handle(key(KeyCode::Up));
        view.handle(key(KeyCode::Down));
        assert_eq!((view.point, view.top), (200, view.max_top()));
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
    fn bare_urls_in_source_comments_are_links() {
        let targets = |raw: &str| -> Vec<(usize, usize, String)> {
            comment_link_spans(raw, 0)
                .into_iter()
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
        };
        let mut view = SourceView::open(&link, 80, 12).unwrap();
        let hits = view.comment_link_line(1).unwrap().to_vec();
        assert_eq!(hits[0].target, "https://example.com/rs");
        assert!(view.comment_link_line(2).is_none());
        assert!(view.comment_link_line(3).is_none());
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn org_link_in_source_comment_is_styled_in_place_and_clickable() {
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
        };
        let mut view = SourceView::open(&link, 80, 12).unwrap();
        let hits = view.comment_link_line(1).unwrap().to_vec();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].target, "file:other.org::*Target");
        assert_eq!((hits[0].start, hits[0].end), (7, 46));
        // A tab before the link moves it to the same stop the canvas uses.
        let tabbed = view.comment_link_line(2).unwrap().to_vec();
        assert_eq!(tabbed[0].target, "file:x.org");
        assert_eq!((tabbed[0].start, tabbed[0].end), (24, 41));
        // `//` in a URL is not a comment, so `v[[1]]` stays code.
        assert!(view.comment_link_line(3).is_none());
        assert_eq!(view.comment_link_line(4).unwrap()[0].target, "file:y.org");

        let comment = "\x1b[38;2;117;113;94m";
        let bat_row = format!("{comment}// See [[file:other.org::*Target][the target]].\x1b[0m");
        let styled = style_link_columns(&bat_row, &hits, 0);
        assert_eq!(
            crate::tui::strip_ansi(&styled),
            "// See [[file:other.org::*Target][the target]]."
        );
        assert!(styled.starts_with(&format!("{comment}// See {COMMENT_LINK_STYLE}[[file:")));
        assert!(styled.contains(&format!("]]\x1b[0m{comment}.")));
        let mut row = Canvas::new(80, 1);
        row.text(
            0,
            0,
            &style_link_columns("\tx(); // tab\t[[file:x.org][x]] tail", &tabbed, 0),
            79,
        );
        let tab_row = row.row_text(0);
        assert_eq!(
            tab_row.trim_end(),
            "        x(); // tab     [[file:x.org][x]] tail"
        );
        assert_eq!(tab_row.find("[[").unwrap(), tabbed[0].start);

        view.cache.insert(0, vec![bat_row.clone()]);
        let mut frame = Canvas::new(200, 60);
        view.draw(&mut frame).unwrap();
        let rows = frame.text_rows();
        let row = rows
            .iter()
            .position(|row| row.contains(" * heading-like [[file:y.org][y]] in a docstring"))
            .unwrap();
        let start = rows[row].find("[[file:y.org").unwrap();
        let end = start + "[[file:y.org][y]]".len();
        let link = frame.row(row)[start];
        assert_eq!(
            link.attrs,
            ov_render::Face::BOLD | ov_render::Face::UNDERLINE
        );
        assert_eq!(frame.palette.rgb_of(link.fg), Some([81, 175, 239]));
        assert_eq!(
            frame.row(row)[end - 1],
            StyledCell {
                glyph: ']' as u32,
                ..link
            }
        );
        assert_eq!(frame.row(row)[end].attrs, 0);
        assert!(rows.iter().any(|row| row.contains("w = v[[1]];")));
        view.handle(Event::Mouse(crossterm::event::MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: hits[0].start as u16,
            row: 1,
            modifiers: KeyModifiers::NONE,
        }));
        assert_eq!(
            view.take_pending_link(),
            Some(("file:other.org::*Target".to_owned(), false))
        );
        view.handle(Event::Mouse(crossterm::event::MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: (hits[0].end - 1) as u16,
            row: 1,
            modifiers: KeyModifiers::ALT,
        }));
        assert_eq!(
            view.take_pending_link(),
            Some(("file:other.org::*Target".to_owned(), true))
        );
        view.handle(Event::Mouse(crossterm::event::MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: hits[0].end as u16,
            row: 1,
            modifiers: KeyModifiers::NONE,
        }));
        assert_eq!(view.take_pending_link(), None);

        // A click moves the hover with no pointer motion: hover the first
        // link, then click the second.
        let second = LinkHit {
            row: 2,
            start: 10,
            end: 20,
            target: "file:y.org".to_owned(),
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
        view.handle(at(MouseEventKind::Moved, hits[0].start, 1));
        assert_eq!(view.hovered_link, Some((1, hits[0].start, hits[0].end)));
        view.handle(at(MouseEventKind::Down(MouseButton::Left), 12, 2));
        assert_eq!(view.hovered_link, Some((2, 10, 20)));
        assert_eq!(view.take_pending_link().unwrap().0, "file:y.org");
        // A click off every link clears it.
        view.handle(at(MouseEventKind::Down(MouseButton::Left), 70, 5));
        assert_eq!(view.hovered_link, None);

        // Isearch sees the literal text of link lines.
        view.handle(Event::Key(KeyEvent::new(
            KeyCode::Char('/'),
            KeyModifiers::NONE,
        )));
        for ch in "file:other".chars() {
            view.handle(Event::Key(KeyEvent::new(
                KeyCode::Char(ch),
                KeyModifiers::NONE,
            )));
        }
        assert_eq!(view.search().unwrap().matches, vec![1]);
        std::fs::remove_file(path).unwrap();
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
        };
        let mut view = SourceView::open(&link, 80, 12).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !view.outline_ready && Instant::now() < deadline {
            view.poll();
            std::thread::sleep(Duration::from_millis(5));
        }
        let key = |code, modifiers| Event::Key(KeyEvent::new(code, modifiers));
        view.handle(key(KeyCode::Char('t'), KeyModifiers::NONE));
        let origin = view.tree_selected;
        view.handle(key(KeyCode::Char('s'), KeyModifiers::CONTROL));
        assert!(view.tree_only() && view.tree_search().is_some());
        for ch in "second".chars() {
            view.handle(key(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        assert_eq!(view.outline[view.tree_selected].line, 3);
        view.handle(key(KeyCode::Char('g'), KeyModifiers::CONTROL));
        assert!(view.tree_only() && view.tree_search().is_none());
        assert_eq!(view.tree_selected, origin);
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
        };
        let mut view = SourceView::open(&link, 80, 24).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while !view.outline_ready && Instant::now() < deadline {
            view.poll();
            std::thread::yield_now();
        }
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
        };
        let mut view = SourceView::open(&link, 80, 12).unwrap();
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
        assert_eq!(view.point, point);
        assert_eq!(view.marks.len(), marks);
        assert!(view.point >= 1);
        view.handle(click(2));
        assert_eq!(view.point, 2);
        std::fs::remove_file(path).unwrap();
    }
}
