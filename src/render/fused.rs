//! The fused single-pass Org renderer, which [`super::Renderer`] runs
//! first for every render.
//!
//! One forward pass over the source lines writes the rows. There is no
//! parse tree: a line classifier finds headings, blocks, drawers, keywords
//! and text, and an object scanner that follows orgize's rules for the
//! covered objects finds each paragraph's inline markup once, into a span
//! arena reused for every paragraph. Every buffer lives in [`Fused`] and is
//! reused by the next render, so a render into warm arenas does not
//! allocate. Org outside the covered subset stops the render with
//! [`Unsupported`], so a caller never gets rows that silently differ from
//! the reference renderer.

use super::{
    bare_url_len, explicit_paragraph_break, heading_bullet, heading_style, inline_style,
    list_marker, looks_like_numbered_list, push_formatted, push_subscript_number, starts_ascii_ci,
    take_cell_drawn, visible_width, CodeBlockSpan, Drawn, HeadingRow, InlineSpan, ParagraphLayout,
    RenderInput, RenderOutput, TodoKeyword, BACKTICK_CODE, FRAME_BG, FRAME_COLOR, LITERAL_CODE,
    LITERAL_ESCAPED, LITERAL_TEXT, ORG_COMMENT_COLOR, ORG_MARKER_COLOR, ORG_PRIORITY_COLOR,
    ORG_TAG_COLOR,
};
use crate::folds::{Fold, Folds};
use crate::tui::faces;
use orgize::SyntaxKind;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// What the render refused: Org it does not cover and where it starts, or
/// (with no offset) a kind of render outside the pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Unsupported {
    pub(crate) offset: Option<usize>,
    pub(crate) what: &'static str,
}

type Result<T> = std::result::Result<T, Unsupported>;

fn unsupported<T>(offset: usize, what: &'static str) -> Result<T> {
    Err(Unsupported {
        offset: Some(offset),
        what,
    })
}

/// Refuses the whole render, before reading the text: a setting or fold
/// state the pass never covers, which is no news for `*log*`.
fn outside<T>(what: &'static str) -> Result<T> {
    Err(Unsupported { offset: None, what })
}

/// A heading's row, as `HeadingRow` without the copied title: the title is
/// a range of the source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FusedHeading {
    pub(crate) row: usize,
    pub(crate) offset: usize,
    pub(crate) level: usize,
    pub(crate) title: (usize, usize),
}

/// The deepest emphasis nesting the scanner follows; deeper nesting is
/// refused.
const MAX_NESTING: u8 = 32;

/// A span kind no scanner emits: marks spans a backtick code span drops.
const DROPPED: SyntaxKind = SyntaxKind::FN_REF;

/// The renderer's arenas. Output and scratch are kept between renders and
/// cleared, never dropped, so a render of a document no larger than one
/// rendered before allocates nothing.
#[cfg(test)]
pub(crate) type Fused = FusedImpl<false>;

#[derive(Default)]
pub(crate) struct FusedImpl<const MAPPED: bool, const KEEP_CLASSIFIED: bool = false> {
    pub(super) conversions: Option<(std::sync::Arc<super::conversion::Facts>, usize)>,
    row_limit: Option<usize>,
    provenance: Vec<super::provenance::Run>,
    line_provenance: Vec<super::provenance::Run>,
    pub(crate) text: String,
    pub(crate) first_lines: Vec<Option<usize>>,
    pub(crate) last_lines: Vec<Option<usize>>,
    pub(crate) headings: Vec<FusedHeading>,
    pub(crate) code_blocks: Vec<CodeBlockSpan>,
    /// The links and anchors drawn, in order.
    pub(crate) drawn: Vec<Drawn>,
    /// The paragraph being filled and its wrap arena.
    paragraph: super::ParagraphArena<MAPPED>,
    /// The wrap arena of rows written one line at a time (headings,
    /// comments, indented lines).
    rows: super::WrapArena<MAPPED>,
    /// Objects of the current scope (a paragraph, a list item's paragraph
    /// or a heading title), in source order.
    spans: Vec<InlineSpan>,
    /// One line's objects after the renderer's own link, URL and math rules.
    line_spans: Vec<InlineSpan>,
    urls: Vec<InlineSpan>,
    /// Top-level text gaps of the scope, and the backtick spans found in them.
    gaps: Vec<(usize, usize)>,
    ticks: Vec<InlineSpan>,
    /// Closing slashes of italics the renderer masks (see
    /// `italic_hides_markup`): they open and close nothing.
    masked: Vec<usize>,
    /// The styles open around the text being written, outermost first.
    styles: Vec<&'static str>,
    /// One rendered line, and a heading's (or an indented line's) text.
    line: String,
    head: String,
    /// Indents of the list items the current line may belong to.
    lists: Vec<usize>,
    /// Look-ahead cursors of the object scanner, so each opener does not
    /// search the rest of its paragraph again: per marker byte, the first
    /// valid closer at or after a position within a scope end
    /// (`(from, end, found)`, `usize::MAX` for none); the two newlines
    /// after the last opener; and per marker byte, its next occurrence (for
    /// italic masking). Queries move forward within a paragraph, so each
    /// cursor passes each byte about once.
    closers: Vec<(usize, usize, usize)>,
    newlines_after: (usize, usize, usize),
    next_marker: Vec<(usize, usize, usize)>,
    /// The end of the paragraph being scanned: the look-ahead limit of
    /// every object in it.
    scope_limit: usize,
    /// Where a bracket link's target and description scans stop, cached
    /// as `(from, found)`, so a line of unclosed `[[` is read once.
    link_stop: (usize, usize),
    description_stop: (usize, usize),
    /// Element look-aheads that failed: a `#+begin_NAME` (by the start of
    /// its name) or a drawer with no end before `until` (the next heading),
    /// so the openers after it up to there do not look ahead again.
    block_miss: (usize, usize, usize),
    drawer_miss: usize,
    blank_count: usize,
    /// Whether the last visible element was a table: the reference loop
    /// separates two tables with a blank row.
    last_visible_was_table: bool,
    /// The level of the last heading drawn, which indents tables.
    heading_level: Option<usize>,
    table: TableArena,
    item_extents: crate::org_scan::ListItemArena,
    /// Sorted request fold offsets for logarithmic nested-element guards.
    fold_offsets: Vec<usize>,
}

/// A table group's arenas: each cell rendered once, measured as it is
/// written, then wrapped into rows from here once the column widths are
/// known.
#[derive(Default)]
struct TableArena {
    /// The rendered cells of the group, packed.
    cells: String,
    conversion: super::conversion::Conversion,
    joined: super::conversion::Joined,
    visual_provenance: Vec<super::provenance::Run>,
    /// Each cell: its range of `cells`, its width, its widest word and
    /// whether it is a number (drawn right-aligned).
    cell_recs: Vec<(usize, usize, usize, usize, bool)>,
    /// Each line of the group: its offset, line number, first cell and cell
    /// count; a rule has no cells.
    lines: Vec<(usize, usize, usize, usize, bool)>,
    widths: Vec<usize>,
    mins: Vec<usize>,
    /// One cell's glyphs (range of `cells`, style, width) and the rows
    /// they wrap into.
    glyphs: Vec<(usize, usize, usize, usize)>,
    current: Vec<(usize, usize, usize, usize)>,
    carry: Vec<(usize, usize, usize, usize)>,
    wrapped: Vec<(usize, usize, usize, usize)>,
    row_bounds: Vec<(usize, usize)>,
    /// The distinct SGR styles of one cell, packed, and the one being read.
    styles: String,
    style_ranges: Vec<(usize, usize)>,
    style: String,
    /// The style [`copy_cell`] last opened.
    active: String,
    /// The wrapped rows of one table row's cells: column, range of
    /// `visual`, width.
    visual: String,
    visual_rows: Vec<(usize, usize, usize, usize)>,
    /// Where each column's rows start in `visual_rows`.
    column_rows: Vec<usize>,
    /// The links and anchors of the group's cells, as each cell drew them;
    /// each cell's range of them (parallel to `cell_recs`); and per column
    /// of the table line being written, the next one its rows take.
    drawn: Vec<Drawn>,
    cell_drawn: Vec<(usize, usize)>,
    drawn_next: Vec<usize>,
}

/// One emphasis marker of the markup rules: the span kind it makes, whether
/// its contents hold other objects (bold) or are literal (code), and
/// whether the renderer draws it. A marker that does not draw still pairs
/// and so hides the markers inside it, as orgize parses it.
#[derive(Clone, Copy)]
struct Emphasis {
    kind: SyntaxKind,
    nests: bool,
    draws: bool,
}

/// The inline markup rules of one render, as data built once before it:
/// Org's emphasis alist and the bytes the object scanner stops at, and the
/// list bullets with the glyphs they show as. The scanner and the line
/// writer read these tables and name no marker themselves, so a user's
/// settings (an `org-emphasis-alist` without `/`, other bullets or glyphs)
/// change the tables, not the code. TODO keywords are data the same way
/// ([`super::TodoKeywords`], from the document's `#+TODO:` lines).
struct Rules {
    triggers: [bool; 256],
    emphasis: [Option<Emphasis>; 128],
    /// Each unordered bullet and the glyph it shows as.
    bullets: [(&'static str, &'static str); 3],
}

impl Rules {
    /// Org rules as the reference renderer has them: orgize's standard
    /// objects, `/` pairs but never draws (the user removed it from
    /// `org-emphasis-alist`), and the bullets of `prettify_list_bullet`.
    const ORG: Rules = {
        let mut triggers = [false; 256];
        let bytes = b"*+/_=~@<[cs\\${^";
        let mut index = 0;
        while index < bytes.len() {
            triggers[bytes[index] as usize] = true;
            index += 1;
        }
        const fn marker(kind: SyntaxKind, nests: bool, draws: bool) -> Option<Emphasis> {
            Some(Emphasis { kind, nests, draws })
        }
        let mut emphasis = [None; 128];
        emphasis[b'*' as usize] = marker(SyntaxKind::BOLD, true, true);
        emphasis[b'+' as usize] = marker(SyntaxKind::STRIKE, true, true);
        emphasis[b'_' as usize] = marker(SyntaxKind::UNDERLINE, true, true);
        emphasis[b'/' as usize] = marker(SyntaxKind::ITALIC, true, false);
        emphasis[b'=' as usize] = marker(SyntaxKind::VERBATIM, false, true);
        emphasis[b'~' as usize] = marker(SyntaxKind::CODE, false, true);
        Rules {
            triggers,
            emphasis,
            bullets: [("- ", "–"), ("+ ", "➤"), ("* ", "•")],
        }
    };

    fn emphasis(&self, byte: u8) -> Option<Emphasis> {
        self.emphasis.get(usize::from(byte)).copied().flatten()
    }
}

fn verify_pre(head: &[u8]) -> bool {
    head.last().is_none_or(|byte| {
        matches!(
            byte,
            b'\t' | b' ' | b'-' | b'(' | b'{' | b'\\' | b'"' | b'\r' | b'\n'
        )
    })
}

/// orgize's closing-marker test at `pos` of `input`.
fn validate_marker(input: &[u8], pos: usize) -> bool {
    if input[pos - 1].is_ascii_whitespace() {
        false
    } else if let Some(post) = input.get(pos + 1) {
        matches!(
            post,
            b' ' | b'\t'
                | b'\r'
                | b'\n'
                | b'-'
                | b'.'
                | b','
                | b';'
                | b':'
                | b'!'
                | b'?'
                | b'\''
                | b')'
                | b'}'
                | b'['
        )
    } else {
        true
    }
}

/// The end of the line starting at `at` (before its newline) and the start
/// of the next line.
fn line_bounds(source: &str, at: usize) -> (usize, usize) {
    match source[at..].find('\n') {
        Some(relative) => (at + relative, at + relative + 1),
        None => (source.len(), source.len()),
    }
}

fn newlines(text: &str) -> usize {
    text.bytes().filter(|byte| *byte == b'\n').count()
}

/// `text.find(pair)` for a two-byte ASCII pattern: a vector search for its
/// first byte, so no substring searcher is set up per call.
fn find_pair(text: &str, pair: [u8; 2]) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut from = 0;
    while let Some(relative) = memchr::memchr(pair[0], &bytes[from..]) {
        let at = from + relative;
        if bytes.get(at + 1) == Some(&pair[1]) {
            return Some(at);
        }
        from = at + 1;
    }
    None
}

/// `org_link_close` with a byte search.
fn link_close(text: &str) -> Option<usize> {
    let mut close = find_pair(text, *b"]]")?;
    while text.as_bytes().get(close + 2) == Some(&b']') {
        close += 1;
    }
    Some(close)
}

/// `text.find("http")` with a byte search.
fn find_http(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut from = 0;
    while let Some(relative) = memchr::memchr(b'h', &bytes[from..]) {
        let at = from + relative;
        if bytes[at..].starts_with(b"http") {
            return Some(at);
        }
        from = at + 1;
    }
    None
}

/// `super::bare_urls` with byte searches for `http` and bracket links.
fn bare_urls_in(
    line: &str,
    offset: usize,
    spans: &[InlineSpan],
    mut found: impl FnMut((usize, usize)),
) {
    let next_link = |from: usize| -> Option<(usize, usize)> {
        let start = from + find_pair(&line[from..], *b"[[")?;
        let end = start + 2 + link_close(&line[start + 2..])? + 2;
        Some((start, end))
    };
    let mut from = 0;
    let mut link = None;
    let mut link_scanned = false;
    while let Some(relative) = find_http(&line[from..]) {
        let at = from + relative;
        from = at + 4;
        if !link_scanned {
            link = next_link(0);
            link_scanned = true;
        }
        while link.is_some_and(|(_, end)| end <= at) {
            link = link.and_then(|(_, end)| next_link(end));
        }
        if let Some((start, end)) = link {
            if start <= at {
                from = end;
                continue;
            }
        }
        if line[..at]
            .chars()
            .next_back()
            .is_some_and(char::is_alphanumeric)
        {
            continue;
        }
        let Some(len) = bare_url_len(&line[at..]) else {
            continue;
        };
        let end = at + len;
        if link.is_some_and(|(start, _)| start < end) {
            continue;
        }
        let (abs_start, abs_end) = (offset + at, offset + end);
        let blocked = spans.iter().any(|&(start, stop, kind)| {
            kind != LITERAL_TEXT
                && start < abs_end
                && stop > abs_start
                && !(matches!(
                    kind,
                    SyntaxKind::BOLD
                        | SyntaxKind::ITALIC
                        | SyntaxKind::UNDERLINE
                        | SyntaxKind::STRIKE
                ) && start < abs_start
                    && stop > abs_end)
        });
        if !blocked {
            found((at, end));
            from = end;
        }
    }
}

fn heading_level(line: &str) -> Option<usize> {
    crate::org_scan::heading_level(line)
}

fn is_blank(line: &str) -> bool {
    line.bytes().all(|byte| byte.is_ascii_whitespace())
}

fn indent_of(line: &str) -> usize {
    line.bytes().take_while(|byte| *byte == b' ').count()
}

/// The start of the first heading at or after `from` whose level is at
/// most `level`, or the end of the source: where a subtree ends.
fn subtree_end(source: &str, from: usize, level: usize) -> usize {
    let mut at = from;
    while at < source.len() {
        if heading_level(&source[at..line_bounds(source, at).0]).is_some_and(|found| found <= level)
        {
            return at;
        }
        match source[at..].find("\n*") {
            Some(relative) => at += relative + 1,
            None => break,
        }
    }
    source.len()
}

/// The start of the next heading line at or after `from`.
fn next_heading(source: &str, from: usize) -> usize {
    subtree_end(source, from, usize::MAX)
}

/// A drawer's first line: `:NAME:` alone, NAME being letters, `-` or `_`.
fn drawer_begin(line: &str) -> bool {
    let trimmed = line.trim_matches([' ', '\t', '\r']);
    trimmed.len() > 2
        && trimmed.starts_with(':')
        && trimmed.ends_with(':')
        && trimmed[1..trimmed.len() - 1]
            .bytes()
            .all(|byte| byte.is_ascii_alphabetic() || byte == b'-' || byte == b'_')
}

/// The start of the line after the drawer's `:END:`, if the drawer whose
/// first line ends at `from` closes before the next heading.
fn drawer_close(source: &str, mut from: usize) -> Option<usize> {
    while from < source.len() {
        let (end, next) = line_bounds(source, from);
        let line = &source[from..end];
        if heading_level(line).is_some() {
            return None;
        }
        let trimmed = line.trim_matches([' ', '\t', '\r']);
        if trimmed.eq_ignore_ascii_case(":END:") {
            return Some(next);
        }
        from = next;
    }
    None
}

fn skip_blank_lines(source: &str, mut from: usize) -> usize {
    while from < source.len() {
        let (end, next) = line_bounds(source, from);
        if !is_blank(&source[from..end]) {
            break;
        }
        from = next;
    }
    from
}

/// `#+KEY: value`: the key, if the line is a keyword.
fn keyword_key(line: &str) -> Option<&str> {
    let rest = line.trim_start_matches([' ', '\t']).strip_prefix("#+")?;
    let key_len = rest
        .bytes()
        .take_while(|byte| !byte.is_ascii_whitespace() && *byte != b':')
        .count();
    (key_len > 0 && rest.as_bytes().get(key_len) == Some(&b':')).then(|| &rest[..key_len])
}

/// A block's name, if the line opens one (`#+begin_NAME`).
fn block_name(line: &str) -> Option<&str> {
    let trimmed = line.trim_start_matches([' ', '\t']);
    if !starts_ascii_ci(trimmed, "#+begin_") {
        return None;
    }
    let rest = &trimmed[8..];
    let len = rest.bytes().take_while(u8::is_ascii_alphabetic).count();
    (len > 0).then(|| &rest[..len])
}

/// The start of the block's `#+end_NAME` line and of the line after it, if
/// the block whose first line ends at `from` closes before the next heading.
fn block_close(
    source: &str,
    mut from: usize,
    name: &str,
) -> std::result::Result<(usize, usize), usize> {
    while from < source.len() {
        let (end, next) = line_bounds(source, from);
        let line = &source[from..end];
        if heading_level(line).is_some() {
            return Err(from);
        }
        let trimmed = line.trim_start_matches([' ', '\t']);
        if starts_ascii_ci(trimmed, "#+end_")
            && trimmed[6..]
                .get(..name.len())
                .is_some_and(|end| end.eq_ignore_ascii_case(name))
            && trimmed[6 + name.len()..].trim().is_empty()
        {
            return Ok((from, next));
        }
        from = next;
    }
    Err(source.len())
}

/// Whether a line opens an element that ends the paragraph before it, as
/// orgize's element positions and parsers decide, for the lines this
/// renderer covers.
fn element_start(line: &str) -> bool {
    let trimmed = line.trim_start_matches([' ', '\t']);
    let Some(&first) = trimmed.as_bytes().first() else {
        return false;
    };
    match first {
        b'#' => trimmed == "#" || trimmed.starts_with("# ") || trimmed.starts_with("#+"),
        b'|' => true,
        b'\\' => trimmed.starts_with("\\begin{"),
        b'[' => footnote_definition(line),
        b':' => trimmed == ":" || trimmed.starts_with(": ") || drawer_begin(trimmed),

        b'-' | b'+' | b'*' | b'0'..=b'9' => {
            let digits = trimmed.bytes().take_while(u8::is_ascii_digit).count();
            list_marker(line, false).is_some()
                || (trimmed.len() >= 5 && trimmed.bytes().all(|byte| byte == b'-'))
                || trimmed.starts_with("+-")
                || (digits == 0 && trimmed.len() == 1 && (first != b'*' || indent_of(line) > 0))
                || (digits > 0
                    && digits + 1 == trimmed.len()
                    && matches!(trimmed.as_bytes()[digits], b'.' | b')'))
        }
        _ => false,
    }
}

/// A heading line, read as orgize reads it; offsets are the source's.
struct Heading {
    offset: usize,
    level: usize,
    keyword: TodoKeyword,
    /// The keyword as written.
    keyword_range: (usize, usize),
    priority_range: Option<(usize, usize)>,
    /// The title, trimmed, and the untrimmed text orgize scans for objects.
    title: (usize, usize),
    title_scope: (usize, usize),
    tags: Option<(usize, usize)>,
}

/// What every line of a render reads.
#[derive(Clone, Copy)]
struct Ctx<'a> {
    source: &'a str,
    color: bool,
    /// Whether blocks are highlighted as they render (`--print`), which
    /// the pass leaves to the reference.
    highlight: bool,
    hide_markers: bool,
    width: usize,
    clip_width: usize,
    fill_width: usize,
    centered: bool,
    folded: &'a Folds,
    folded_item: bool,
    show_drawers: bool,
    layout: ParagraphLayout,
    rules: &'a Rules,
    /// The document's TODO keywords.
    todo: &'a super::TodoKeywords,
}

fn push_all_mapped<const RECORD: bool>(
    out: &mut String,
    runs: &mut Vec<super::provenance::Run>,
    styles: &[&str],
) {
    for style in styles {
        super::provenance::appearance_if::<RECORD>(out, runs, style);
    }
}

/// An emphasis or code marker, as `inline_text`'s `push_marker` writes it.
#[allow(clippy::too_many_arguments)] // Marker styling and copied source correspondence.
fn push_marker<const RECORD: bool>(
    out: &mut String,
    marker: &str,
    color: bool,
    closing: bool,
    styles: &[&'static str],
    resume: &str,
    runs: &mut Vec<super::provenance::Run>,
    source: usize,
) {
    if color {
        if closing {
            super::provenance::appearance_if::<RECORD>(out, runs, "\x1b[0m");
            push_all_mapped::<RECORD>(out, runs, styles);
        }
        super::provenance::appearance_if::<RECORD>(out, runs, ORG_MARKER_COLOR.ansi);
    }
    super::provenance::copy_if::<RECORD>(out, runs, marker, source);
    if color {
        super::provenance::appearance_if::<RECORD>(out, runs, "\x1b[0m");
        push_all_mapped::<RECORD>(out, runs, styles);
        super::provenance::appearance_if::<RECORD>(out, runs, resume);
    }
}

/// Raw Org macro/snippet objects have no collected reference inline spans.
/// Recognize only their bounded single-line grammar and retain their typed text.
fn raw_object_end(source: &str, start: usize, end: usize) -> Option<usize> {
    let text = &source[start..end];
    if let Some(rest) = text.strip_prefix("{{{") {
        let name = rest
            .bytes()
            .take_while(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
            .count();
        if name == 0 || !rest.as_bytes()[0].is_ascii_alphabetic() {
            return None;
        }
        let suffix = &rest[name..];
        let consumed = if suffix.starts_with("}}}") {
            3 + name + 3
        } else if suffix.starts_with('(') {
            let close = suffix.find(")}}}")?;
            if suffix[..close].contains('\n') {
                return None;
            }
            3 + name + close + 4
        } else {
            return None;
        };
        Some(start + consumed)
    } else if let Some(rest) = text.strip_prefix("@@") {
        let name = rest
            .bytes()
            .take_while(|byte| byte.is_ascii_alphanumeric() || *byte == b'-')
            .count();
        if name == 0 || rest.as_bytes().get(name) != Some(&b':') {
            return None;
        }
        let content = &rest[name + 1..];
        let close = content.find("@@")?;
        if content[..close].contains('\n') {
            return None;
        }
        Some(start + 2 + name + 1 + close + 2)
    } else {
        None
    }
}

fn footnote_definition(line: &str) -> bool {
    footnote_extent(line, 0, line.len())
        .is_some_and(|(stop, definition)| definition.is_none() && stop > 5)
}

/// A footnote label and optional balanced inline definition. Unproved multiline
/// definitions stay on the reference path; bracket depth is bounded by extent.
fn footnote_extent(
    source: &str,
    start: usize,
    end: usize,
) -> Option<(usize, Option<(usize, usize)>)> {
    let text = source.get(start..end)?.strip_prefix("[fn:")?;
    let label = text
        .bytes()
        .take_while(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        .count();
    let at = start + 4 + label;
    match source.as_bytes().get(at) {
        Some(b']') => Some((at + 1, None)),
        Some(b':') => {
            let mut brackets = 1usize;
            for (relative, byte) in source.as_bytes()[at + 1..end].iter().enumerate() {
                match byte {
                    b'[' => brackets += 1,
                    b']' => {
                        brackets -= 1;
                        if brackets == 0 {
                            let close = at + 1 + relative;
                            return Some((close + 1, Some((at + 1, close))));
                        }
                    }
                    b'\n' => return None,
                    _ => {}
                }
            }
            None
        }
        _ => None,
    }
}

/// Opaque inline Babel objects follow orgize's first-close, single-line grammar.
/// They remain typed and never execute code or collect nested inline faces.
fn babel_object_end(source: &str, start: usize, end: usize) -> Option<usize> {
    fn group(text: &str, at: usize, open: u8, close: u8) -> Option<usize> {
        if text.as_bytes().get(at) != Some(&open) {
            return None;
        }
        let stop = text[at + 1..]
            .bytes()
            .position(|byte| byte == close || byte == b'\n')?;
        let stop = at + 1 + stop;
        (text.as_bytes()[stop] == close).then_some(stop + 1)
    }
    let text = &source[start..end];
    let mut at;
    if text.starts_with("src_") {
        at = 4;
        at += text[at..]
            .bytes()
            .take_while(|byte| !byte.is_ascii_whitespace() && !matches!(byte, b'[' | b'{'))
            .count();
        if at == 4 {
            return None;
        }
        if text.as_bytes().get(at) == Some(&b'[') {
            at = group(text, at, b'[', b']')?;
        }
        at = group(text, at, b'{', b'}')?;
    } else if text.starts_with("call_") {
        at = 5;
        at += text[at..]
            .bytes()
            .take_while(|byte| !matches!(byte, b'[' | b'\n' | b'(' | b')'))
            .count();
        if text.as_bytes().get(at) == Some(&b'[') {
            at = group(text, at, b'[', b']')?;
        }
        at = group(text, at, b'(', b')')?;
        if text.as_bytes().get(at) == Some(&b'[') {
            at = group(text, at, b'[', b']')?;
        }
    } else {
        return None;
    }
    Some(start + at)
}

fn diary_end(source: &str, start: usize, end: usize) -> Option<usize> {
    let body = source.get(start..end)?.strip_prefix("<%%(")?;
    let close = body
        .bytes()
        .position(|byte| matches!(byte, b')' | b'>' | b'\n'))?;
    body[close..]
        .starts_with(")>")
        .then_some(start + 4 + close + 2)
}

/// orgize's CLOCK grammar, with the reference's shared unclosed-marker decision
/// for its duration arrow. The closer query reads at most two source lines.
fn clock_line(source: &str, start: usize, end: usize) -> bool {
    let line = &source[start..end];
    let trimmed = line.trim_start_matches([' ', '\t']);
    let Some(rest) = trimmed.strip_prefix("CLOCK:") else {
        return false;
    };
    let mut at = start + line.len() - rest.len();
    let bytes = source.as_bytes();
    let spaces = |at: usize| {
        bytes[at..end]
            .iter()
            .take_while(|byte| matches!(byte, b' ' | b'\t'))
            .count()
    };
    at += spaces(at);
    if !matches!(bytes.get(at), Some(b'<' | b'[')) {
        return false;
    }
    let Some(stop) = timestamp_end(source, at, end) else {
        return false;
    };
    at = stop;
    at += spaces(at);
    if bytes.get(at..at + 2) == Some(b"=>") {
        let arrow = at;
        at += 2;
        at += spaces(at);
        let hours = bytes[at..end]
            .iter()
            .take_while(|byte| byte.is_ascii_digit())
            .count();
        at += hours;
        if hours == 0 || bytes.get(at) != Some(&b':') {
            return false;
        }
        at += 1;
        let minutes = bytes[at..end]
            .iter()
            .take_while(|byte| byte.is_ascii_digit())
            .count();
        at += minutes;
        if minutes == 0 {
            return false;
        }
        let mut newline_count = 0;
        let mut second_newline = usize::MAX;
        let mut closers = [usize::MAX; 2];
        let mut found = 0;
        for index in arrow + 1..bytes.len() {
            if bytes[index] == b'\n' {
                newline_count += 1;
                if newline_count == 2 {
                    second_newline = index;
                    break;
                }
            }
            if bytes[index] == b'=' && !bytes[index - 1].is_ascii_whitespace() && found < 2 {
                closers[found] = index;
                found += 1;
            }
        }
        if super::unclosed_marker_candidate(bytes, arrow, closers, second_newline) {
            return false;
        }
    }
    at += spaces(at);
    at == end || at + 1 == end && bytes.get(at) == Some(&b'\r')
}

/// A calendar timestamp's source extent, following orgize's date, optional
/// day name/time and repeater/delay grammar without building an AST. Diary
/// objects use their separate scanner; malformed calendar candidates fall back.
pub(super) fn timestamp_end(source: &str, start: usize, limit: usize) -> Option<usize> {
    fn digits(bytes: &[u8], at: usize, count: usize) -> bool {
        bytes
            .get(at..at + count)
            .is_some_and(|part| part.iter().all(u8::is_ascii_digit))
    }
    fn time(bytes: &[u8], at: usize) -> bool {
        digits(bytes, at, 2) && bytes.get(at + 2) == Some(&b':') && digits(bytes, at + 3, 2)
    }
    fn single(
        source: &str,
        start: usize,
        close: u8,
        allow_time_range: bool,
    ) -> Option<(usize, bool)> {
        let bytes = source.as_bytes();
        let mut at = start + 1;
        let mut time_range = false;
        if !digits(bytes, at, 4)
            || bytes.get(at + 4) != Some(&b'-')
            || !digits(bytes, at + 5, 2)
            || bytes.get(at + 7) != Some(&b'-')
            || !digits(bytes, at + 8, 2)
        {
            return None;
        }
        at += 10;
        let spaces = |at: usize| {
            bytes[at..]
                .iter()
                .take_while(|byte| matches!(byte, b' ' | b'\t'))
                .count()
        };
        let ws = spaces(at);
        if ws > 0 {
            let name = at + ws;
            let length = source[name..]
                .chars()
                .take_while(|ch| {
                    !ch.is_ascii_whitespace()
                        && !ch.is_ascii_digit()
                        && !matches!(ch, '+' | '-' | ']' | '>' | '.')
                })
                .map(char::len_utf8)
                .sum::<usize>();
            if length > 0 {
                at = name + length;
            }
        }
        let ws = spaces(at);
        if ws > 0 && time(bytes, at + ws) {
            at += ws + 5;
            if bytes.get(at) == Some(&b'-') {
                if !allow_time_range || !time(bytes, at + 1) {
                    return None;
                }
                at += 6;
                time_range = true;
            }
        }
        loop {
            let ws = spaces(at);
            let marker = at + ws;
            if ws == 0 || bytes.get(marker) == Some(&close) {
                at = marker;
                break;
            }
            let rest = &source[marker..];
            let mark = if rest.starts_with("++") || rest.starts_with(".+") || rest.starts_with("--")
            {
                2
            } else if rest.starts_with(['+', '-']) {
                1
            } else {
                return None;
            };
            let value = marker + mark;
            let count = bytes[value..]
                .iter()
                .take_while(|byte| byte.is_ascii_digit())
                .count();
            if count == 0
                || !matches!(
                    bytes.get(value + count),
                    Some(b'h' | b'd' | b'w' | b'm' | b'y')
                )
            {
                return None;
            }
            at = value + count + 1;
        }
        (bytes.get(at) == Some(&close)).then_some((at + 1, time_range))
    }
    let source = &source[..limit];
    let open = *source.as_bytes().get(start)?;
    let close = if open == b'<' { b'>' } else { b']' };
    let (end, time_range) = single(source, start, close, true)?;
    if !time_range && source[end..].starts_with("--") {
        if source.as_bytes().get(end + 2) != Some(&open) {
            return None;
        }
        single(source, end + 2, close, false).map(|(end, _)| end)
    } else {
        Some(end)
    }
}

/// Only complete planning lines immediately after a heading are admitted.
/// Orgize requires uppercase keywords, calendar timestamps and no trailing text.
fn planning_line(line: &str) -> bool {
    let mut at = 0;
    let mut entries = 0;
    loop {
        at += line.as_bytes()[at..]
            .iter()
            .take_while(|byte| matches!(byte, b' ' | b'\t'))
            .count();
        if at == line.len() {
            return entries > 0;
        }
        let Some(keyword) = ["SCHEDULED:", "DEADLINE:", "CLOSED:"]
            .iter()
            .find(|keyword| line[at..].starts_with(**keyword))
        else {
            return false;
        };
        at += keyword.len();
        at += line.as_bytes()[at..]
            .iter()
            .take_while(|byte| matches!(byte, b' ' | b'\t'))
            .count();
        if !matches!(line.as_bytes().get(at), Some(b'<' | b'[')) {
            return false;
        }
        let Some(end) = timestamp_end(line, at, line.len()) else {
            return false;
        };
        at = end;
        entries += 1;
    }
}

/// `inline_text`'s `render_range` with the open styles on a stack instead
/// of a string per nesting level.
fn render_range<const RECORD: bool>(
    out: &mut String,
    ctx: &Ctx<'_>,
    spans: &[InlineSpan],
    styles: &mut Vec<&'static str>,
    drawn: &mut Vec<Drawn>,
    runs: &mut Vec<super::provenance::Run>,
    range: (usize, usize),
) -> Result<()> {
    let source = ctx.source;
    let color = ctx.color;
    let mut cursor = range.0;
    // Spans are sorted by start: those inside span `index` follow it, so
    // a span's contents recurse over that slice only, and the walk then
    // jumps past it. Every span is visited once per nesting level it is
    // inside, not once per span of the line.
    let mut index = 0;
    while index < spans.len() {
        let (start, end, kind) = spans[index];
        let inside = index + 1 + spans[index + 1..].partition_point(|span| span.0 < end);
        let nested = &spans[index + 1..inside];
        if kind == LITERAL_TEXT || start < cursor || end > range.1 || start < range.0 {
            index += 1;
            continue;
        }
        super::provenance::copy_if::<RECORD>(out, runs, &source[cursor..start], cursor);
        let text = &source[start..end];
        if kind == SyntaxKind::LINK
            && !text.starts_with("[[")
            && bare_url_len(text) == Some(text.len())
        {
            if color {
                super::provenance::appearance_if::<RECORD>(out, runs, faces::LINK.ansi);
                drawn.push(Drawn::link(start, end));
            }
            super::provenance::copy_if::<RECORD>(out, runs, text, start);
            if color {
                super::provenance::appearance_if::<RECORD>(out, runs, "\x1b[0m");
                push_all_mapped::<RECORD>(out, runs, styles);
            }
        } else if kind == SyntaxKind::LINK {
            link_labels::<RECORD>(out, ctx, nested, styles, drawn, runs, start, text)?;
            if color {
                push_all_mapped::<RECORD>(out, runs, styles);
            }
        } else if matches!(
            kind,
            SyntaxKind::TIMESTAMP_ACTIVE | SyntaxKind::TIMESTAMP_INACTIVE
        ) {
            if color {
                super::provenance::appearance_if::<RECORD>(out, runs, inline_style(kind));
            }
            super::provenance::copy_if::<RECORD>(out, runs, text, start);
            if color {
                super::provenance::appearance_if::<RECORD>(out, runs, "\x1b[0m");
                push_all_mapped::<RECORD>(out, runs, styles);
            }
        } else if matches!(kind, SyntaxKind::SUPERSCRIPT | SyntaxKind::SUBSCRIPT) {
            let inner = (start + 2, end - 1);
            let upper = kind == SyntaxKind::SUPERSCRIPT;
            let rendered_start = out.len();
            if !nested.is_empty()
                || !crate::latex::org_script_into(&source[inner.0..inner.1], upper, out)
            {
                let style = if upper {
                    super::ORG_SUPERSCRIPT_COLOR
                } else {
                    super::ORG_SUBSCRIPT_COLOR
                }
                .ansi;
                if color {
                    super::provenance::appearance_if::<RECORD>(out, runs, style);
                }
                styles.push(style);
                render_range::<RECORD>(out, ctx, nested, styles, drawn, runs, inner)?;
                styles.pop();
                if color {
                    super::provenance::appearance_if::<RECORD>(out, runs, "\x1b[0m");
                    push_all_mapped::<RECORD>(out, runs, styles);
                }
            } else if RECORD {
                super::provenance::push(
                    runs,
                    super::provenance::Run {
                        kind: super::provenance::Kind::Replacement,
                        rendered: rendered_start..out.len(),
                        source: start..end,
                    },
                );
            }
        } else if matches!(
            kind,
            SyntaxKind::CODE
                | SyntaxKind::VERBATIM
                | SyntaxKind::BOLD
                | SyntaxKind::UNDERLINE
                | SyntaxKind::STRIKE
                | BACKTICK_CODE
        ) {
            if end - start >= 2 {
                let style = inline_style(kind);
                let markers = !ctx.hide_markers;
                if markers {
                    push_marker::<RECORD>(
                        out,
                        &text[..1],
                        color,
                        false,
                        styles,
                        style,
                        runs,
                        start,
                    );
                } else if color {
                    super::provenance::appearance_if::<RECORD>(out, runs, style);
                }
                if !markers {
                    super::provenance::hidden_if::<RECORD>(runs, out.len(), start..start + 1);
                }
                styles.push(style);
                render_range::<RECORD>(
                    out,
                    ctx,
                    nested,
                    styles,
                    drawn,
                    runs,
                    (start + 1, end - 1),
                )?;
                styles.pop();
                if !markers {
                    super::provenance::hidden_if::<RECORD>(runs, out.len(), end - 1..end);
                }
                if markers {
                    push_marker::<RECORD>(
                        out,
                        &text[text.len() - 1..],
                        color,
                        true,
                        styles,
                        "",
                        runs,
                        end - 1,
                    );
                } else if color {
                    super::provenance::appearance_if::<RECORD>(out, runs, "\x1b[0m");
                    push_all_mapped::<RECORD>(out, runs, styles);
                }
            }
        } else if matches!(kind, SyntaxKind::TARGET | SyntaxKind::RADIO_TARGET)
            && ctx.layout.decorations.is_plain()
        {
            super::provenance::copy_if::<RECORD>(out, runs, text, start);
        } else if matches!(kind, SyntaxKind::TARGET | SyntaxKind::RADIO_TARGET) {
            if color {
                super::provenance::appearance_if::<RECORD>(out, runs, super::ORG_ANCHOR_STYLE.ansi);
                // The anchor's target as the viewer names it: the text
                // after the first `<<`, up to the first `>>`.
                let name = start + 2;
                let close = source[name..end].find(">>").map_or(end, |at| name + at);
                drawn.push(Drawn::anchor(name, close));
            }
            super::provenance::decoration_if::<RECORD>(out, runs, super::ORG_ANCHOR_GLYPH);
            if color {
                super::provenance::appearance_if::<RECORD>(out, runs, "\x1b[0m");
                push_all_mapped::<RECORD>(out, runs, styles);
            }
        } else {
            return unsupported(start, "inline object");
        }
        cursor = end;
        index = inside;
    }
    super::provenance::copy_if::<RECORD>(out, runs, &source[cursor..range.1], cursor);
    Ok(())
}

/// `link_labels` for one bracket link at `offset`: its label in the link
/// face. The label is drawn uncoloured through the objects inside it that
/// the line kept (`spans`); one that would need math or a custom ID lookup
/// is not covered.
#[allow(clippy::too_many_arguments)] // Existing link inputs plus shared copied-run sink.
fn link_labels<const RECORD: bool>(
    out: &mut String,
    ctx: &Ctx<'_>,
    spans: &[InlineSpan],
    styles: &mut Vec<&'static str>,
    drawn: &mut Vec<Drawn>,
    runs: &mut Vec<super::provenance::Run>,
    offset: usize,
    text: &str,
) -> Result<()> {
    let plain = Ctx {
        color: false,
        ..*ctx
    };
    let mut rest = text;
    let mut rest_offset = offset;
    while let Some(start) = find_pair(rest, *b"[[") {
        super::provenance::copy_if::<RECORD>(out, runs, &rest[..start], rest_offset);
        let after = &rest[start + 2..];
        let Some(end) = link_close(after) else {
            super::provenance::copy_if::<RECORD>(out, runs, &rest[start..], rest_offset + start);
            return Ok(());
        };
        let link = &after[..end];
        if ctx.layout.decorations.is_plain() {
            // Org's own link: the target kept, and the label when there is one.
            super::provenance::copy_if::<RECORD>(out, runs, "[[", rest_offset + start);
            match link.split_once("][") {
                Some((target, label)) if !label.is_empty() => {
                    if label.contains('$') {
                        return unsupported(rest_offset + start, "math in a link label");
                    }
                    super::provenance::copy_if::<RECORD>(
                        out,
                        runs,
                        target,
                        rest_offset + start + 2,
                    );
                    super::provenance::copy_if::<RECORD>(
                        out,
                        runs,
                        "][",
                        rest_offset + start + 2 + target.len(),
                    );
                    let from = rest_offset + start + 4 + target.len();
                    let to = from + label.len();
                    let first = spans.partition_point(|span| span.0 < from);
                    let last = spans.partition_point(|span| span.0 < to);
                    render_range::<RECORD>(
                        out,
                        &plain,
                        &spans[first..last],
                        styles,
                        drawn,
                        runs,
                        (from, to),
                    )?;
                }
                split => super::provenance::copy_if::<RECORD>(
                    out,
                    runs,
                    split.map_or(link, |(target, _)| target),
                    rest_offset + start + 2,
                ),
            }
            super::provenance::copy_if::<RECORD>(out, runs, "]]", rest_offset + start + 2 + end);
            rest_offset += start + 2 + end + 2;
            rest = &after[end + 2..];
            continue;
        }
        if ctx.color {
            super::provenance::appearance_if::<RECORD>(out, runs, faces::LINK.ansi);
            let from = rest_offset + start + 2;
            let target = link.split_once("][").map_or(link, |(target, _)| target);
            drawn.push(Drawn::link(from, from + target.len()));
        }
        let visible_source = match link.split_once("][") {
            Some((target, label)) if !label.is_empty() => {
                rest_offset + start + 4 + target.len()
                    ..rest_offset + start + 4 + target.len() + label.len()
            }
            split => {
                let target = split.map_or(link, |(target, _)| target);
                rest_offset + start + 2..rest_offset + start + 2 + target.len()
            }
        };
        super::provenance::hidden_if::<RECORD>(
            runs,
            out.len(),
            rest_offset + start..visible_source.start,
        );
        match link.split_once("][") {
            Some((target, label)) if !label.is_empty() => {
                if label.contains('$') {
                    return unsupported(rest_offset + start, "math in a link label");
                }
                let from = rest_offset + start + 4 + target.len();
                let to = from + label.len();
                let first = spans.partition_point(|span| span.0 < from);
                let last = spans.partition_point(|span| span.0 < to);
                // Uncoloured, so the open styles are never written.
                render_range::<RECORD>(
                    out,
                    &plain,
                    &spans[first..last],
                    styles,
                    drawn,
                    runs,
                    (from, to),
                )?;
            }
            split => {
                let target = split.map_or(link, |(target, _)| target);
                if target.starts_with('#') {
                    return unsupported(rest_offset + start, "custom ID link");
                }
                super::provenance::copy_if::<RECORD>(out, runs, target, rest_offset + start + 2);
            }
        }
        super::provenance::hidden_if::<RECORD>(
            runs,
            out.len(),
            visible_source.end..rest_offset + start + 2 + end + 2,
        );
        if ctx.color {
            super::provenance::appearance_if::<RECORD>(out, runs, "\x1b[0m");
        }
        rest_offset += start + 2 + end + 2;
        rest = &after[end + 2..];
    }
    super::provenance::copy_if::<RECORD>(out, runs, rest, rest_offset);
    Ok(())
}

/// The kinds a bracket link is not found inside, as `inline_text` has them.
fn hides_links(kind: SyntaxKind) -> bool {
    matches!(
        kind,
        SyntaxKind::CODE
            | SyntaxKind::VERBATIM
            | SyntaxKind::LATEX_FRAGMENT
            | BACKTICK_CODE
            | LITERAL_CODE
            | LITERAL_ESCAPED
            | LITERAL_TEXT
    )
}

impl<const MAPPED: bool, const KEEP_CLASSIFIED: bool> FusedImpl<MAPPED, KEEP_CLASSIFIED> {
    fn clear(&mut self) {
        self.text.clear();
        self.first_lines.clear();
        self.last_lines.clear();
        self.headings.clear();
        self.code_blocks.clear();
        self.drawn.clear();
        self.provenance.clear();
        self.line_provenance.clear();
        self.paragraph.conversion.clear();
        self.paragraph.joined.clear();
        self.paragraph.layout.clear();
        self.spans.clear();
        self.lists.clear();
        self.fold_offsets.clear();
        self.reset_cursors();
        self.block_miss = (0, 0, 0);
        self.drawer_miss = 0;
        self.blank_count = 0;
        self.last_visible_was_table = false;
        self.heading_level = None;
        self.paragraph.text.clear();
        self.paragraph.line_starts.clear();
        self.paragraph.list_continuation_indent = None;
        self.paragraph.per_line = false;
    }

    fn rows(&self) -> usize {
        self.first_lines.len()
    }

    fn remaining_rows(&self) -> Option<usize> {
        self.row_limit
            .map(|limit| limit.saturating_sub(self.rows()))
    }

    fn row_limit_reached(&self) -> bool {
        self.remaining_rows() == Some(0)
    }

    /// Hands the rendered rows to `out` by swapping buffers, so `out`'s
    /// old buffers become the next render's and nothing is copied or
    /// allocated; heading titles are copied into `out`'s own strings.
    pub(super) fn move_into(&mut self, source: &str, out: &mut RenderOutput) {
        std::mem::swap(&mut self.text, &mut out.text);
        std::mem::swap(&mut self.first_lines, &mut out.source_first_lines);
        std::mem::swap(&mut self.last_lines, &mut out.source_lines);
        std::mem::swap(&mut self.code_blocks, &mut out.code_blocks);
        std::mem::swap(&mut self.drawn, &mut out.drawn);
        // Either width can need more classified runs. Both exchanged buffers
        // retain the largest warm capacity, independent of resize order.
        let capacity = self.provenance.capacity().max(out.provenance.capacity());
        self.provenance
            .reserve_exact(capacity.saturating_sub(self.provenance.len()));
        out.provenance
            .reserve_exact(capacity.saturating_sub(out.provenance.len()));
        std::mem::swap(&mut self.provenance, &mut out.provenance);
        self.paragraph
            .layout
            .share_capacity(&mut out.conversion_layout);
        std::mem::swap(&mut self.paragraph.layout, &mut out.conversion_layout);
        out.headings.truncate(self.headings.len());
        for (index, heading) in self.headings.iter().enumerate() {
            let title = &source[heading.title.0..heading.title.1];
            if let Some(row) = out.headings.get_mut(index) {
                row.row = heading.row;
                row.offset = heading.offset;
                row.level = heading.level;
                row.title.clear();
                row.title.push_str(title);
            } else {
                out.headings.push(HeadingRow {
                    row: heading.row,
                    offset: heading.offset,
                    level: heading.level,
                    title: title.to_owned(),
                });
            }
        }
        out.fallback = None;
    }

    fn push_rows(&mut self, line: usize, count: usize) {
        for _ in 0..count {
            self.first_lines.push(Some(line));
            self.last_lines.push(Some(line));
        }
    }

    /// The caller supplies an explicit empty producer fragment. Physical
    /// blanks own their Copy0 anchor; discarded inline text owns only the
    /// source authority proved before its whitespace was removed.
    fn push_blank_row(&mut self, source: &str, line: usize, width: usize) {
        self.rows.row_limit = self.remaining_rows();
        let count = push_formatted::<MAPPED, KEEP_CLASSIFIED>(
            &mut self.text,
            &mut self.rows,
            "",
            width,
            false,
            false,
            "",
            None,
            super::FormattedPlacement::Left,
            Some((
                source,
                &self.line_provenance,
                &mut self.provenance,
                Some(super::FormattedRecipe {
                    joined: &mut self.paragraph.joined,
                    layout: &mut self.paragraph.layout,
                    prefix: 0,
                }),
            )),
        );
        self.push_rows(line, count);
    }

    fn fold_inside(&self, start: usize, end: usize) -> bool {
        let at = self.fold_offsets.partition_point(|offset| *offset < start);
        self.fold_offsets
            .get(at)
            .is_some_and(|offset| *offset < end)
    }

    fn flush(&mut self, fill_width: usize) {
        self.paragraph.flush(
            &mut self.text,
            &mut self.first_lines,
            &mut self.last_lines,
            &mut self.provenance,
            fill_width,
        );
    }

    /// Renders `input` as the reference renderer does, or refuses before
    /// the first difference: Markdown, literal spans, unproved
    /// folds, and coloured blocks that the render would
    /// highlight itself are outside the pass, as are the objects and
    /// elements [`Unsupported`] names.
    pub(super) fn render(&mut self, input: &RenderInput<'_>) -> Result<()> {
        self.render_with_budget(input, None)
    }

    pub(super) fn render_with_budget(
        &mut self,
        input: &RenderInput<'_>,
        row_limit: Option<usize>,
    ) -> Result<()> {
        let (facts, base) = self
            .conversions
            .as_ref()
            .map_or((None, 0), |(facts, base)| (Some(facts.clone()), *base));
        self.paragraph.joined.configure(
            facts.clone(),
            base,
            super::conversion::Policy {
                theme: faces::generation(),
                plain: input.layout.decorations.is_plain(),
                color: input.color,
                markers: faces::settings().hides_emphasis_markers(),
            },
        );
        self.table.joined.configure(
            facts,
            base,
            super::conversion::Policy {
                theme: faces::generation(),
                plain: input.layout.decorations.is_plain(),
                color: input.color,
                markers: faces::settings().hides_emphasis_markers(),
            },
        );
        let RenderInput {
            source,
            width,
            color,
            folded,
            show_drawers,
            highlight_source_blocks,
            layout,
            literals,
            todo,
        } = *input;
        // A document supplies its keywords; other text reads its own.
        let own_todo;
        let todo = match todo {
            Some(todo) => todo,
            None => {
                own_todo = super::TodoKeywords::scan(source);
                &*own_todo
            }
        };
        self.clear();
        self.row_limit = row_limit;
        self.paragraph.row_limit = row_limit;
        if layout.markdown {
            return outside("markdown");
        }
        if !literals.is_empty() {
            return outside("literal spans");
        }
        for (at, fold) in folded.iter() {
            self.fold_offsets.push(at);
            let heading = source
                .get(at..)
                .is_some_and(|rest| heading_level(rest).is_some())
                && (at == 0 || source.as_bytes()[at - 1] == b'\n');
            let line = source
                .get(at..)
                .and_then(|rest| rest.lines().next())
                .unwrap_or("");
            let supported_element = match fold {
                Fold::Subtree => crate::org_scan::list_item_indent(line).is_some(),
                Fold::Block => {
                    block_name(line).is_some_and(|name| !name.eq_ignore_ascii_case("center"))
                }
                Fold::Drawer => drawer_begin(line),
                _ => false,
            };
            if !(heading && !matches!(fold, Fold::Block | Fold::Drawer) || supported_element) {
                return outside("item, block or drawer fold");
            }
        }
        self.fold_offsets.sort_unstable();
        let highlight = color && highlight_source_blocks;
        if highlight {
            // The reference highlights blocks as it renders them: refuse at
            // the first block opener, without rendering up to it. A mixed
            // case opener is refused when the render reaches it.
            let opener = ["#+begin_", "#+BEGIN_"]
                .iter()
                .filter_map(|opener| memchr::memmem::find(source.as_bytes(), opener.as_bytes()))
                .min();
            if let Some(at) = opener {
                return unsupported(at, "block highlighted in the render");
            }
        }
        let ctx = Ctx {
            source,
            color,
            highlight,
            hide_markers: faces::settings().hides_emphasis_markers()
                && !layout.decorations.is_plain(),
            width: layout.columns(width),
            clip_width: width,
            fill_width: layout.width(width),
            centered: false,
            folded,
            folded_item: false,
            show_drawers,
            layout,
            rules: &Rules::ORG,
            todo,
        };
        let fill_width = ctx.fill_width;
        self.paragraph.per_line = layout.decorations.is_plain();
        let reserve = source.len() + source.len() / 2;
        if self.text.capacity() < reserve {
            self.text.reserve(reserve - self.text.len());
        }
        let rows = source.len() / 32;
        if self.first_lines.capacity() < rows {
            self.first_lines.reserve(rows);
            self.last_lines.reserve(rows);
        }
        let mut offset = 0;
        let mut line_no = 0;
        let mut current_level = 0;
        // Lines before `scope_end` take their objects from `spans`.
        let mut scope_end = 0;
        // A children fold's hidden range, reached after its heading's body.
        let mut pending: Option<(usize, usize)> = None;
        let mut after_heading = false;
        while offset < source.len() {
            if self.row_limit_reached() {
                break;
            }
            if let Some((from, to)) = pending.filter(|(from, _)| *from == offset) {
                self.flush(fill_width);
                if self.row_limit_reached() {
                    break;
                }
                line_no += newlines(&source[from..to]);
                offset = to;
                pending = None;
                continue;
            }
            let (end, next) = line_bounds(source, offset);
            let line = source[offset..end].trim_end_matches('\r');
            line_no += 1;
            if let Some(level) = heading_level(line) {
                self.flush(fill_width);
                if self.row_limit_reached() {
                    break;
                }
                self.lists.clear();
                let heading = self.parse_heading(ctx.todo, offset, line, level);
                let title = &source[heading.title.0..heading.title.1];
                let comment = title == "COMMENT" || title.starts_with("COMMENT ");
                // The subtree's end is looked up only for a heading that
                // hides it, so an open outline is not scanned ahead.
                if !show_drawers && ((level == 1 && title == "meta") || comment) {
                    // Hidden with its subtree, as drawers are hidden.
                    let end = subtree_end(source, next, level);
                    line_no += newlines(&source[next..end]);
                    offset = end;
                    continue;
                }
                let mut skip_to = None;
                let fold = match folded.get(offset) {
                    Some(Fold::Subtree) => {
                        skip_to = Some(subtree_end(source, next, level));
                        Some(Fold::Subtree)
                    }
                    Some(fold @ (Fold::Body | Fold::Children)) => {
                        let end = subtree_end(source, next, level);
                        let body_end = next_heading(source, next).min(end);
                        let hidden = if fold == Fold::Body {
                            next.min(body_end)..body_end
                        } else {
                            body_end..end
                        };
                        if fold == Fold::Body {
                            skip_to = Some(body_end);
                        } else {
                            pending = Some((body_end, end));
                        }
                        (!source[hidden].trim().is_empty()).then_some(fold)
                    }
                    Some(Fold::Block | Fold::Drawer) | None => None,
                };
                current_level = level.min((ctx.width / 3).max(1));
                self.render_heading(&ctx, &heading, fold, current_level, line_no)?;
                self.heading_level = Some(level);
                self.last_visible_was_table = false;
                self.blank_count = 0;
                after_heading = true;
                offset = next;
                if let Some(to) = skip_to {
                    line_no += newlines(&source[next..to]);
                    offset = to;
                }
                continue;
            }
            let trimmed = line.trim_start_matches([' ', '\t']);
            let after_heading = std::mem::replace(&mut after_heading, false);
            if after_heading
                && (trimmed.starts_with("SCHEDULED:")
                    || trimmed.starts_with("DEADLINE:")
                    || trimmed.starts_with("CLOSED:"))
                && !planning_line(line)
            {
                return unsupported(offset, "planning line");
            }
            if is_blank(line) {
                self.flush(fill_width);
                if self.row_limit_reached() {
                    break;
                }
                self.blank_count += 1;
                if self.blank_count <= 1 && !self.text.is_empty() {
                    self.line_provenance.clear();
                    super::provenance::blank_if::<MAPPED>(
                        &mut self.line_provenance,
                        0,
                        offset..offset + line.len(),
                    );
                    self.push_blank_row(source, line_no, fill_width);
                }
                if self.blank_count >= 2 {
                    self.lists.clear();
                }
                offset = next;
                continue;
            }
            // Drawers, clocks and keywords are hidden, with the blank lines
            // after them.
            if drawer_begin(line) && offset >= self.drawer_miss {
                let Some(after) = drawer_close(source, next) else {
                    // No `:END:` before the next heading: not a drawer, and
                    // no drawer opener before that heading has one either.
                    // The line is text, as orgize reads it.
                    self.drawer_miss = next_heading(source, next);
                    self.render_text_line(&ctx, offset, line, line_no, current_level)?;
                    offset = next;
                    continue;
                };
                self.flush(fill_width);
                if self.row_limit_reached() {
                    break;
                }
                if show_drawers {
                    line_no = self.render_drawer(&ctx, offset, after, line_no, current_level)?;
                    offset = after;
                    continue;
                }
                let skip_to = skip_blank_lines(source, after);
                line_no += newlines(&source[next..skip_to]);
                offset = skip_to;
                continue;
            }
            if trimmed.starts_with("CLOCK:") && clock_line(source, offset, end) {
                if !show_drawers {
                    self.flush(fill_width);
                    if self.row_limit_reached() {
                        break;
                    }
                    let skip_to = skip_blank_lines(source, next);
                    line_no += newlines(&source[next..skip_to]);
                    offset = skip_to;
                    continue;
                }
                if offset >= scope_end {
                    self.spans.clear();
                    self.gaps.clear();
                    self.masked.clear();
                    self.objects(&ctx, offset, end, 0)?;
                    self.render_text_line(&ctx, offset, line, line_no, current_level)?;
                    offset = next;
                    continue;
                }
            }
            if let Some(key) = keyword_key(line) {
                if show_drawers || key.eq_ignore_ascii_case("results") {
                    self.spans.clear();
                    self.gaps.clear();
                    self.masked.clear();
                    self.render_text_line(&ctx, offset, line, line_no, current_level)?;
                    offset = next;
                    continue;
                }
                self.flush(fill_width);
                if self.row_limit_reached() {
                    break;
                }
                let skip_to = skip_blank_lines(source, next);
                line_no += newlines(&source[next..skip_to]);
                offset = skip_to;
                continue;
            }
            if let Some(name) = block_name(line) {
                // A block needs its end line before the next heading. When
                // an earlier opener of the same name found none, none of the
                // openers up to that heading can: no look-ahead again.
                let (until, name_at, name_len) = self.block_miss;
                let missed = offset < until
                    && source[name_at..name_at + name_len].eq_ignore_ascii_case(name);
                let closed = if missed {
                    Err(until)
                } else {
                    block_close(source, next, name)
                };
                if let Err(until) = closed {
                    let name_at = name.as_ptr() as usize - source.as_ptr() as usize;
                    self.block_miss = (until, name_at, name.len());
                }
                if let Ok((end_line, after)) = closed {
                    if name.eq_ignore_ascii_case("center") {
                        self.flush(fill_width);
                        if self.row_limit_reached() {
                            break;
                        }
                        line_no = self.render_center(&ctx, next, end_line, after, line_no)?;
                        offset = after;
                        continue;
                    }
                    self.flush(fill_width);
                    if self.row_limit_reached() {
                        break;
                    }
                    self.blank_count = 0;
                    self.last_visible_was_table = false;
                    line_no =
                        self.render_block(&ctx, offset, end_line, after, line_no, current_level)?;
                    offset = after;
                    continue;
                }
            }
            if trimmed.starts_with("#+") {
                if show_drawers {
                    self.spans.clear();
                    self.gaps.clear();
                    self.render_text_line(&ctx, offset, line, line_no, current_level)?;
                    offset = next;
                    continue;
                }
                if !line.starts_with("#+") {
                    return unsupported(offset, "indented #+ line");
                }
                self.flush(fill_width);
                if self.row_limit_reached() {
                    break;
                }
                offset = next;
                continue;
            }
            if trimmed.starts_with('|') {
                self.flush(fill_width);
                if self.row_limit_reached() {
                    break;
                }
                let (after, lines) = self.render_table(&ctx, offset, line_no, current_level)?;
                line_no += lines - 1;
                offset = after;
                continue;
            }
            if trimmed.starts_with("\\begin{") {
                return unsupported(offset, "latex environment");
            }
            if footnote_definition(line) {
                // orgize's column-zero FN_DEF keeps its remainder as raw
                // TEXT, rather than recursively parsing paragraph objects.
                self.spans.clear();
                self.gaps.clear();
                self.masked.clear();
                self.reset_cursors();
                self.scope_limit = end;
                self.render_text_line(&ctx, offset, line, line_no, current_level)?;
                offset = next;
                continue;
            }
            // The line's objects: a paragraph line (or a list item's) takes
            // them from its paragraph, scanned once when the paragraph
            // starts; element lines have none.
            let marker = list_marker(line, false);
            let item_hidden = if marker.is_some() && folded.get(offset) == Some(Fold::Subtree) {
                self.item_extents
                    .scan(source, offset)
                    .first()
                    .map(|item| item.hidden(source))
                    .filter(|range| !range.is_empty())
            } else {
                None
            };
            let indent = indent_of(line);
            let depth = marker.map_or(indent, |(item, _)| item);
            while self.lists.last().is_some_and(|top| *top >= depth) {
                self.lists.pop();
            }
            let paragraph_line = marker.is_some() || !element_start(line);
            if paragraph_line && offset >= scope_end {
                scope_end = if item_hidden.is_some() {
                    end
                } else {
                    self.scope_end(source, next, marker.map(|(item, _)| item))
                };
                self.spans.clear();
                self.gaps.clear();
                self.masked.clear();
                let mut from = offset;
                if let Some((tag_end, content)) = item_tag(line) {
                    // A description item's tag is scanned apart from its
                    // text, and is no paragraph for backtick code.
                    self.objects(&ctx, offset, offset + tag_end, 0)?;
                    self.gaps.clear();
                    from = offset + content;
                }
                self.objects(&ctx, from, scope_end, 0)?;
                self.backtick_spans(&ctx)?;
            } else if !paragraph_line {
                self.spans.clear();
            }
            if let Some((item, _)) = marker {
                self.lists.push(item);
            }
            let item_ctx = Ctx {
                folded_item: item_hidden.is_some(),
                ..ctx
            };
            self.render_text_line(&item_ctx, offset, line, line_no, current_level)?;
            if let Some(hidden) = item_hidden {
                self.flush(fill_width);
                if self.row_limit_reached() {
                    break;
                }
                line_no += newlines(&source[next..hidden.end]);
                offset = hidden.end;
            } else {
                offset = next;
            }
        }
        self.flush(fill_width);
        // End with exactly one newline; the row count is known, so the
        // text is not scanned again for it.
        let trailing = if self.row_limit_reached() {
            1.min(self.text.len())
        } else {
            self.text.len() - self.text.trim_end_matches('\n').len()
        };
        let rows = self.rows();
        self.text.truncate(self.text.len() - trailing);
        let lines = if self.text.is_empty() {
            1
        } else {
            rows + 1 - trailing
        };
        if self.text.is_empty() && rows == 0 {
            super::push_source_free_row::<MAPPED, KEEP_CLASSIFIED>(
                &mut self.text,
                &mut self.provenance,
                &mut self.paragraph.layout,
                source,
            );
        } else {
            self.text.push('\n');
        }
        self.paragraph.layout.trim(self.text.len());
        self.first_lines.resize(lines, None);
        self.last_lines.resize(lines, None);
        Ok(())
    }

    /// The end of the paragraph whose first line ends at `next`: the next
    /// blank line, heading or element start, or a line indented no deeper
    /// than the list item it would continue.
    fn scope_end(&self, source: &str, mut next: usize, item: Option<usize>) -> usize {
        let bound = item.or_else(|| self.lists.last().copied());
        while next < source.len() {
            let (end, after) = line_bounds(source, next);
            let line = &source[next..end];
            if is_blank(line)
                || heading_level(line).is_some()
                || element_start(line)
                || bound.is_some_and(|item| indent_of(line) <= item)
            {
                break;
            }
            next = after;
        }
        next
    }

    /// The paragraph-level objects of `start..end`, as orgize's standard
    /// object scan finds them, into `spans`: only those on one line, which
    /// are the ones the renderer draws. Objects the renderer draws that this
    /// scan does not cover stop the render.
    fn objects(&mut self, ctx: &Ctx<'_>, start: usize, end: usize, depth: u8) -> Result<()> {
        let src = ctx.source.as_bytes();
        if depth == 0 {
            self.reset_cursors();
            self.scope_limit = end;
        }
        let mut i = start;
        'outer: while i < end {
            let mut pos = i;
            loop {
                if end - i < 2 || pos >= end {
                    break 'outer;
                }
                let Some(relative) = src[pos..end]
                    .iter()
                    .position(|byte| ctx.rules.triggers[usize::from(*byte)])
                else {
                    break 'outer;
                };
                let p = pos + relative;
                pos = p + 1;
                if end - p < 2 {
                    break 'outer;
                }
                if src[p] == b'/' && self.masked.binary_search(&p).is_ok() {
                    continue;
                }
                if let Some(object_end) = self.object_at(ctx, p, end, &src[i..p], depth)? {
                    if depth == 0 {
                        self.gaps.push((i, p));
                    }
                    i = object_end;
                    continue 'outer;
                }
            }
        }
        if depth == 0 {
            self.gaps.push((i, end));
        }
        Ok(())
    }

    fn object_at(
        &mut self,
        ctx: &Ctx<'_>,
        p: usize,
        end: usize,
        head: &[u8],
        depth: u8,
    ) -> Result<Option<usize>> {
        let src = ctx.source.as_bytes();
        let next = src.get(p + 1).copied().unwrap_or(0);
        let emphasis = ctx.rules.emphasis(src[p]).filter(|_| verify_pre(head));
        if let Some(emphasis) = emphasis {
            let Some(close) = self.emphasis(src, p, end, src[p]) else {
                return Ok(None);
            };
            let object_end = close + 1;
            if !emphasis.draws {
                // An emphasis that does not draw (Org's italic for this
                // user) still pairs, as orgize parses it; one that hides
                // other markup does not even pair (the reference renderer
                // parses again with its markers masked).
                if self.italic_hides_markup(ctx, p, object_end) {
                    let at = self.masked.partition_point(|masked| *masked < close);
                    self.masked.insert(at, close);
                    return Ok(None);
                }
            } else if !src[p..object_end].contains(&b'\n') {
                self.spans.push((p, object_end, emphasis.kind));
            }
            // Deeper nesting than any document writes is refused, so the
            // scan and the writers recurse a bounded depth.
            if emphasis.nests {
                if depth >= MAX_NESTING {
                    return unsupported(p, "emphasis nested too deep");
                }
                self.objects(ctx, p + 1, close, depth + 1)?;
            }
            return Ok(Some(object_end));
        }
        match src[p] {
            b'[' => {
                if next == b'[' {
                    return self.link(ctx, p, end, depth);
                }
                if next.is_ascii_digit() || next == b'/' || next == b'%' {
                    let digits = src[p + 1..end]
                        .iter()
                        .take_while(|byte| byte.is_ascii_digit())
                        .count();
                    if digits == 4 && src.get(p + 5) == Some(&b'-') {
                        let Some(stop) = timestamp_end(ctx.source, p, end) else {
                            return unsupported(p, "inactive timestamp");
                        };
                        self.spans.push((p, stop, SyntaxKind::TIMESTAMP_INACTIVE));
                        return Ok(Some(stop));
                    }
                    // A statistics cookie (`[1/3]`, `[50%]`) shows as typed.
                    let mut at = p + 1 + digits;
                    let cookie = match src.get(at) {
                        Some(b'%') => {
                            at += 1;
                            true
                        }
                        Some(b'/') => {
                            at += 1;
                            at += src[at..end]
                                .iter()
                                .take_while(|byte| byte.is_ascii_digit())
                                .count();
                            true
                        }
                        _ => false,
                    };
                    if cookie && src.get(at) == Some(&b']') && at < end {
                        return Ok(Some(at + 1));
                    }
                    return Ok(None);
                }
                if src[p..end].starts_with(b"[fn:") {
                    let Some((stop, definition)) = footnote_extent(ctx.source, p, end) else {
                        return unsupported(p, "footnote reference");
                    };
                    if let Some((from, to)) = definition {
                        if depth >= MAX_NESTING {
                            return unsupported(p, "footnote nested too deep");
                        }
                        self.objects(ctx, from, to, depth + 1)?;
                    }
                    return Ok(Some(stop));
                }
                Ok(None)
            }
            b'<' => {
                if next == b'<' {
                    return Ok(self.target(src, p, end));
                }
                if next == b'%' {
                    return diary_end(ctx.source, p, end).map(Some).ok_or(Unsupported {
                        offset: Some(p),
                        what: "diary timestamp",
                    });
                }
                if !next.is_ascii_digit() {
                    return Ok(None);
                }
                let Some(stop) = timestamp_end(ctx.source, p, end) else {
                    return unsupported(p, "timestamp");
                };
                self.spans.push((p, stop, SyntaxKind::TIMESTAMP_ACTIVE));
                Ok(Some(stop))
            }
            b'@' if next == b'@' => {
                raw_object_end(ctx.source, p, end)
                    .map(Some)
                    .ok_or(Unsupported {
                        offset: Some(p),
                        what: "export snippet",
                    })
            }
            b'{' if src[p..end].starts_with(b"{{{") => raw_object_end(ctx.source, p, end)
                .map(Some)
                .ok_or(Unsupported {
                    offset: Some(p),
                    what: "macro",
                }),
            b'c' if verify_pre(head) && src[p..end].starts_with(b"call_") => {
                babel_object_end(ctx.source, p, end)
                    .map(Some)
                    .ok_or(Unsupported {
                        offset: Some(p),
                        what: "inline call",
                    })
            }
            b's' if verify_pre(head) && src[p..end].starts_with(b"src_") => {
                babel_object_end(ctx.source, p, end)
                    .map(Some)
                    .ok_or(Unsupported {
                        offset: Some(p),
                        what: "inline source",
                    })
            }
            b'$' => unsupported(p, "latex fragment"),
            b'\\' if next == b'\\' && (p + 2 == end || src.get(p + 2) == Some(&b'\n')) => {
                Ok(Some(p + 2))
            }
            b'\\' => unsupported(p, "entity, latex or line break"),
            b'^' | b'_' if next == b'{' => {
                if head.last().is_none_or(|byte| matches!(byte, b' ' | b'\t')) {
                    return Ok(None);
                }
                let mut braces = 1usize;
                let mut stop = None;
                for (relative, byte) in src[p + 2..end].iter().enumerate() {
                    match byte {
                        b'{' => braces += 1,
                        b'}' => {
                            braces -= 1;
                            if braces == 0 {
                                stop = Some(p + 3 + relative);
                                break;
                            }
                        }
                        b'\n' => return unsupported(p, "multiline script"),
                        _ => {}
                    }
                }
                let Some(stop) = stop else {
                    return unsupported(p, "unclosed script");
                };
                if depth >= MAX_NESTING {
                    return unsupported(p, "script nested too deep");
                }
                self.spans.push((
                    p,
                    stop,
                    if src[p] == b'^' {
                        SyntaxKind::SUPERSCRIPT
                    } else {
                        SyntaxKind::SUBSCRIPT
                    },
                ));
                self.objects(ctx, p + 2, stop - 1, depth + 1)?;
                Ok(Some(stop))
            }
            _ => Ok(None),
        }
    }

    fn reset_cursors(&mut self) {
        self.closers.clear();
        self.closers.resize(128, (usize::MAX, 0, 0));
        self.next_marker.clear();
        self.next_marker.resize(128, (usize::MAX, 0, 0));
        self.newlines_after = (usize::MAX, 0, 0);
        self.scope_limit = usize::MAX;
        self.link_stop = (usize::MAX, 0);
        self.description_stop = (usize::MAX, 0);
    }

    /// orgize's emphasis: the closing marker's index, if `p` opens one: the
    /// first valid closer after it with at most one newline between (the
    /// renderer draws neither kind that spans lines, but the pairing
    /// consumes the markers inside). Both are found through cursors that
    /// only move forward, so a paragraph of unclosed openers costs its
    /// length, not its length squared.
    fn emphasis(&mut self, src: &[u8], p: usize, end: usize, marker: u8) -> Option<usize> {
        if end - p < 3 || src[p + 1].is_ascii_whitespace() {
            return None;
        }
        let closer = self.closer(src, p + 2, end, marker)?;
        // The second newline after `p`: a closer at or past it is too far.
        let (from, first, second) = self.newlines_after;
        let second = if from <= p + 1 && p < first {
            second
        } else {
            let next = |at: usize| {
                memchr::memchr(b'\n', &src[at.min(end)..end]).map_or(usize::MAX, |r| at + r)
            };
            let first = next(p + 1);
            let second = if first == usize::MAX {
                usize::MAX
            } else {
                next(first + 1)
            };
            self.newlines_after = (p + 1, first, second);
            second
        };
        (closer < second).then_some(closer)
    }

    /// The first valid closer of `marker` at or after `from`, before `end`.
    fn closer(&mut self, src: &[u8], from: usize, end: usize, marker: u8) -> Option<usize> {
        let slot = usize::from(marker);
        let (cached_from, cached_end, found) = self.closers[slot];
        let masked =
            |at: usize, masked: &[usize]| marker == b'/' && masked.binary_search(&at).is_ok();
        // `found` is `usize::MAX` for none, which every position precedes.
        if cached_end == end
            && cached_from <= from
            && from <= found
            && (found == usize::MAX || !masked(found, &self.masked))
        {
            return (found != usize::MAX).then_some(found);
        }
        let mut at = from;
        let found = loop {
            let Some(relative) = memchr::memchr(marker, &src[at.min(end)..end]) else {
                break usize::MAX;
            };
            let idx = at + relative;
            if !masked(idx, &self.masked) && validate_marker(&src[..end], idx) {
                break idx;
            }
            at = idx + 1;
        };
        self.closers[slot] = (from, end, found);
        (found != usize::MAX).then_some(found)
    }

    /// orgize's bracket link at `p`: its end, recorded when on one line,
    /// with the objects of its description. The renderer's own link rule
    /// drops those objects, except when one of them is code or verbatim,
    /// which keeps orgize's link and draws its label with them.
    fn link(&mut self, ctx: &Ctx<'_>, p: usize, end: usize, depth: u8) -> Result<Option<usize>> {
        let src = ctx.source.as_bytes();
        // The target runs to the first `<`, `>`, newline or `]`; the
        // description to the first `[` or `]`. Both stops are cached, since
        // the next `[[` before them stops at the same place.
        let (from, found) = self.link_stop;
        let mut at = if from <= p + 2 && p + 2 <= found {
            found
        } else {
            let found = src[p + 2..end]
                .iter()
                .position(|byte| matches!(byte, b'<' | b'>' | b'\n' | b']'))
                .map_or(end, |relative| p + 2 + relative);
            self.link_stop = (p + 2, found);
            found
        };
        let mut description = None;
        if src.get(at..at + 2) == Some(b"][") {
            let (from, found) = self.description_stop;
            let desc = if from <= at + 2 && at + 2 <= found {
                found
            } else {
                let found = memchr::memchr2(b'[', b']', &src[(at + 2).min(end)..end])
                    .map_or(end, |relative| at + 2 + relative);
                self.description_stop = (at + 2, found);
                found
            };
            description = Some((at + 2, desc));
            at = desc;
        }
        if src.get(at..at + 2) != Some(b"]]") || at + 2 > end {
            return Ok(None);
        }
        let object_end = at + 2;
        if src[p..object_end].contains(&b'\n') {
            return unsupported(p, "multiline link description");
        }
        self.spans.push((p, object_end, SyntaxKind::LINK));
        if let Some((from, to)) = description {
            self.objects(ctx, from, to, depth + 1)?;
        }
        Ok(Some(object_end))
    }

    /// orgize's radio target (`<<<x>>>`) or target (`<<x>>`) at `p`: its end.
    /// The objects inside a radio target are never drawn: the anchor glyph
    /// replaces its text.
    fn target(&mut self, src: &[u8], p: usize, end: usize) -> Option<usize> {
        for (open, kind) in [(3, SyntaxKind::RADIO_TARGET), (2, SyntaxKind::TARGET)] {
            if !src[p..end].starts_with(&b"<<<"[..open]) {
                continue;
            }
            let from = p + open;
            let mut at = from;
            while at < end && !matches!(src[at], b'<' | b'\n' | b'>') {
                at += 1;
            }
            let text = &src[from..at];
            if text.first().is_some_and(|byte| *byte != b' ')
                && text.last().is_some_and(|byte| *byte != b' ')
                && src[at..end].starts_with(&b">>>"[..open])
            {
                self.spans.push((p, at + open, kind));
                return Some(at + open);
            }
        }
        None
    }

    /// `super::italic_hides_markup`, looking ahead to the end of the
    /// paragraph (the reference looks to the next blank line, which can be
    /// paragraphs later) through a cursor per marker.
    fn italic_hides_markup(&mut self, ctx: &Ctx<'_>, start: usize, end: usize) -> bool {
        if end - start < 2 {
            return false;
        }
        let bytes = ctx.source.as_bytes();
        let limit = self.scope_limit.min(bytes.len());
        let inner = &bytes[start + 1..end - 1];
        for marker in 0..128u8 {
            if !ctx
                .rules
                .emphasis(marker)
                .is_some_and(|emphasis| emphasis.draws)
                || inner.iter().filter(|byte| **byte == marker).count() % 2 == 0
            {
                continue;
            }
            let slot = usize::from(marker);
            let (from, cached_limit, found) = self.next_marker[slot];
            let next = if cached_limit == limit && from <= end && end <= found {
                found
            } else {
                let found = memchr::memchr(marker, &bytes[end.min(limit)..limit])
                    .map_or(usize::MAX, |relative| end + relative);
                self.next_marker[slot] = (end, limit, found);
                found
            };
            if next < limit {
                return true;
            }
        }
        false
    }

    /// `super::add_backtick_spans` over the scope's own text.
    fn backtick_spans(&mut self, ctx: &Ctx<'_>) -> Result<()> {
        let source = ctx.source;
        let bytes = source.as_bytes();
        self.ticks.clear();
        let mut consumed = 0;
        for &(start, end) in &self.gaps {
            let mut at = start.max(consumed);
            while at < end {
                let Some(relative) = source[at..end].find('`') else {
                    break;
                };
                let open = at + relative;
                let close = bytes[open + 1..]
                    .iter()
                    .position(|byte| matches!(byte, b'`' | b'\n'))
                    .map(|relative| open + 1 + relative);
                match close {
                    Some(close) if bytes[close] == b'`' && close > open + 1 => {
                        self.ticks.push((open, close + 1, BACKTICK_CODE));
                        at = close + 1;
                        consumed = at;
                    }
                    _ => at = open + 1,
                }
            }
        }
        if self.ticks.is_empty() {
            return Ok(());
        }
        let mut accepted = 0;
        for index in 0..self.ticks.len() {
            let (start, end, _) = self.ticks[index];
            let first = self.spans.partition_point(|span| span.0 < start);
            let inside = first + self.spans[first..].partition_point(|span| span.0 < end);
            if self.spans[first..inside]
                .iter()
                .any(|span| span.1 > end || span.2 == SyntaxKind::LINK)
                || source[start..end].contains("[[")
            {
                continue;
            }
            for span in &mut self.spans[first..inside] {
                span.2 = DROPPED;
            }
            self.ticks[accepted] = self.ticks[index];
            accepted += 1;
        }
        if accepted == 0 {
            return Ok(());
        }
        self.spans.retain(|span| span.2 != DROPPED);
        self.spans.extend_from_slice(&self.ticks[..accepted]);
        self.spans
            .sort_unstable_by_key(|(start, end, _)| (*start, usize::MAX - *end));
        Ok(())
    }

    /// `inline_text` of `source[start..end]` into `out`, in the styles on
    /// `self.styles`.
    fn inline(&mut self, ctx: &Ctx<'_>, out: &mut String, start: usize, end: usize) -> Result<()> {
        self.line_provenance.clear();
        self.inline_append(ctx, out, start, end)
    }

    fn inline_append(
        &mut self,
        ctx: &Ctx<'_>,
        out: &mut String,
        start: usize,
        end: usize,
    ) -> Result<()> {
        let line = &ctx.source[start..end];
        let first = self.spans.partition_point(|span| span.0 < start);
        let last = self.spans.partition_point(|span| span.0 < end);
        self.line_spans.clear();
        self.line_spans.extend_from_slice(&self.spans[first..last]);
        let mut changed = false;
        let mut search_from = 0;
        while let Some(relative) = find_pair(&line[search_from..], *b"[[") {
            let link_start = search_from + relative;
            let Some(relative_end) = link_close(&line[link_start + 2..]) else {
                break;
            };
            let link_end = link_start + 2 + relative_end + 2;
            let (from, to) = (start + link_start, start + link_end);
            if !self
                .line_spans
                .iter()
                .any(|&(s, e, kind)| hides_links(kind) && s < to && e > from)
            {
                self.line_spans.retain(|&(s, e, _)| s >= to || e <= from);
                self.line_spans.push((from, to, SyntaxKind::LINK));
                changed = true;
            }
            search_from = link_end;
        }
        if find_http(line).is_some() {
            self.urls.clear();
            let urls = &mut self.urls;
            bare_urls_in(line, start, &self.line_spans, |(s, e)| {
                urls.push((start + s, start + e, SyntaxKind::LINK));
            });
            if !self.urls.is_empty() {
                self.line_spans.extend_from_slice(&self.urls);
                self.line_spans
                    .sort_unstable_by_key(|(s, e, _)| (*s, usize::MAX - *e));
            }
        }
        // `inline_text`'s single-dollar math rule: not covered, so a line
        // it would find math in stops the render.
        let bytes = line.as_bytes();
        let mut index = 0;
        while let Some(relative) = memchr::memchr(b'$', &bytes[index..]) {
            let open = index + relative;
            index = open + 1;
            if (open > 0 && matches!(bytes[open - 1], b'$' | b'\\'))
                || bytes.get(open + 1) == Some(&b'$')
                || self.line_spans.iter().any(|&(s, e, kind)| {
                    (hides_links(kind) || kind == SyntaxKind::LINK)
                        && s <= start + open
                        && start + open < e
                })
            {
                continue;
            }
            let Some(close) = bytes[open + 1..]
                .iter()
                .position(|byte| *byte == b'$')
                .map(|relative| open + 1 + relative)
            else {
                break;
            };
            let after = line[close + 1..].chars().next();
            if close > open + 1
                && !matches!(bytes[open + 1], b' ' | b'\t' | b',' | b';' | b'.')
                && !matches!(bytes[close - 1], b' ' | b'\t' | b',' | b'.')
                && after.is_none_or(|ch| ch.is_whitespace() || ch.is_ascii_punctuation())
            {
                return unsupported(start + open, "dollar math");
            }
        }
        if changed {
            self.line_spans
                .sort_unstable_by_key(|(s, e, _)| (*s, usize::MAX - *e));
        }
        render_range::<MAPPED>(
            out,
            ctx,
            &self.line_spans,
            &mut self.styles,
            &mut self.drawn,
            &mut self.line_provenance,
            (start, end),
        )
    }

    fn parse_heading(
        &self,
        todo: &super::TodoKeywords,
        offset: usize,
        line: &str,
        level: usize,
    ) -> Heading {
        let parts = crate::org_scan::heading_parts(line, level, |word| todo.kind(word));
        let range = |range: std::ops::Range<usize>| (offset + range.start, offset + range.end);
        Heading {
            offset,
            level,
            keyword: parts.keyword.as_ref().map_or(TodoKeyword::None, |word| {
                TodoKeyword::from_str(Some(&line[word.clone()]), parts.done.unwrap_or(false))
            }),
            keyword_range: parts.keyword.map_or((0, 0), range),
            priority_range: parts.priority_range.map(range),
            title: range(parts.title),
            title_scope: range(parts.title_scope),
            tags: parts.tags.map(range),
        }
    }

    fn render_heading(
        &mut self,
        ctx: &Ctx<'_>,
        heading: &Heading,
        fold: Option<Fold>,
        current_level: usize,
        line_no: usize,
    ) -> Result<()> {
        self.line_provenance.clear();
        let color = ctx.color;
        let layout = ctx.layout;
        let level = heading.level;
        let source = ctx.source;
        let face = heading.keyword.face();
        let style = heading_style(level, face == Some("DONE"));
        // The title is its own scope.
        self.spans.clear();
        self.gaps.clear();
        self.masked.clear();
        self.objects(ctx, heading.title_scope.0, heading.title_scope.1, 0)?;
        let mut head = std::mem::take(&mut self.head);
        head.clear();
        for star in 1..current_level {
            if color {
                super::provenance::appearance_if::<MAPPED>(
                    &mut head,
                    &mut self.line_provenance,
                    faces::ORG_HIDE.ansi,
                );
            }
            super::provenance::copy_if::<MAPPED>(
                &mut head,
                &mut self.line_provenance,
                "*",
                heading.offset + star - 1,
            );
            if color {
                super::provenance::appearance_if::<MAPPED>(
                    &mut head,
                    &mut self.line_provenance,
                    "\x1b[0m",
                );
            }
        }
        if color {
            super::provenance::appearance_if::<MAPPED>(
                &mut head,
                &mut self.line_provenance,
                heading_style(level, false),
            );
        }
        super::provenance::heading_star_if::<MAPPED>(
            &mut head,
            &mut self.line_provenance,
            heading_bullet(level, layout.decorations),
            heading.offset + level - 1,
        );
        if color {
            super::provenance::appearance_if::<MAPPED>(
                &mut head,
                &mut self.line_provenance,
                "\x1b[0m",
            );
        }
        if layout.headings.level_numbers {
            if color {
                super::provenance::appearance_if::<MAPPED>(
                    &mut head,
                    &mut self.line_provenance,
                    faces::ORG_LEVEL_NUMBER.ansi,
                );
            }
            let start = head.len();
            push_subscript_number(&mut head, level);
            if MAPPED {
                super::provenance::push(
                    &mut self.line_provenance,
                    super::provenance::Run {
                        kind: super::provenance::Kind::Decoration,
                        rendered: start..head.len(),
                        source: 0..0,
                    },
                );
            }
            if color {
                super::provenance::appearance_if::<MAPPED>(
                    &mut head,
                    &mut self.line_provenance,
                    "\x1b[0m",
                );
            }
        }
        if color {
            super::provenance::appearance_if::<MAPPED>(&mut head, &mut self.line_provenance, style);
        }
        super::provenance::decoration_if::<MAPPED>(&mut head, &mut self.line_provenance, " ");
        if heading.keyword != TodoKeyword::None {
            let word = &source[heading.keyword_range.0..heading.keyword_range.1];
            let marker = if layout.mode_keyword_face(word).is_some() {
                None
            } else {
                heading.keyword.marker()
            };
            let keyword_face = if color {
                let own = layout.keyword_face(word);
                if own.is_empty() {
                    super::todo_style(face.unwrap_or(""))
                } else {
                    own
                }
            } else {
                ""
            };
            for part in layout
                .headings
                .keyword_markers
                .parts(marker, word)
                .into_iter()
                .flatten()
            {
                super::provenance::appearance_if::<MAPPED>(
                    &mut head,
                    &mut self.line_provenance,
                    keyword_face,
                );
                if part == word {
                    super::provenance::copy_if::<MAPPED>(
                        &mut head,
                        &mut self.line_provenance,
                        part,
                        heading.keyword_range.0,
                    );
                } else if layout.headings.keyword_markers == super::KeywordMarkers::Replace {
                    super::provenance::replacement_if::<MAPPED>(
                        &mut head,
                        &mut self.line_provenance,
                        part,
                        (heading.keyword_range.0)..(heading.keyword_range.0) + word.len(),
                    );
                } else {
                    super::provenance::decoration_if::<MAPPED>(
                        &mut head,
                        &mut self.line_provenance,
                        part,
                    );
                }
                if color {
                    super::provenance::appearance_if::<MAPPED>(
                        &mut head,
                        &mut self.line_provenance,
                        "\x1b[0m",
                    );
                    super::provenance::appearance_if::<MAPPED>(
                        &mut head,
                        &mut self.line_provenance,
                        style,
                    );
                }
                super::provenance::decoration_if::<MAPPED>(
                    &mut head,
                    &mut self.line_provenance,
                    " ",
                );
            }
        }
        if let Some((start, end)) = heading.priority_range {
            if color {
                super::provenance::appearance_if::<MAPPED>(
                    &mut head,
                    &mut self.line_provenance,
                    ORG_PRIORITY_COLOR.ansi,
                );
            }
            super::provenance::copy_if::<MAPPED>(
                &mut head,
                &mut self.line_provenance,
                &source[start..end],
                start,
            );
            if color {
                super::provenance::appearance_if::<MAPPED>(
                    &mut head,
                    &mut self.line_provenance,
                    "\x1b[0m",
                );
                super::provenance::appearance_if::<MAPPED>(
                    &mut head,
                    &mut self.line_provenance,
                    style,
                );
            }
            super::provenance::decoration_if::<MAPPED>(&mut head, &mut self.line_provenance, " ");
        }
        let title_offset = head.len();
        self.styles.clear();
        self.styles.push(style);
        let rendered = if heading.keyword == TodoKeyword::None
            && source[heading.title.0..heading.title.1].starts_with("COMMENT ")
        {
            if color {
                super::provenance::appearance_if::<MAPPED>(
                    &mut head,
                    &mut self.line_provenance,
                    ORG_COMMENT_COLOR.ansi,
                );
            }
            super::provenance::copy_if::<MAPPED>(
                &mut head,
                &mut self.line_provenance,
                "COMMENT",
                heading.title.0,
            );
            if color {
                super::provenance::appearance_if::<MAPPED>(
                    &mut head,
                    &mut self.line_provenance,
                    "\x1b[0m",
                );
                super::provenance::appearance_if::<MAPPED>(
                    &mut head,
                    &mut self.line_provenance,
                    style,
                );
            }
            super::provenance::decoration_if::<MAPPED>(&mut head, &mut self.line_provenance, " ");
            self.inline_append(ctx, &mut head, heading.title.0 + 8, heading.title.1)
        } else {
            self.inline_append(ctx, &mut head, heading.title.0, heading.title.1)
        };
        self.styles.clear();
        if let Err(error) = rendered {
            self.head = head;
            return Err(error);
        }
        let mapped_title_start = heading.title.0
            + if heading.keyword == TodoKeyword::None
                && source[heading.title.0..heading.title.1].starts_with("COMMENT ")
            {
                8
            } else {
                0
            };
        super::provenance::prefix_if::<MAPPED>(
            &mut self.line_provenance,
            title_offset,
            heading.offset..mapped_title_start,
        );
        let (line_end, _) = line_bounds(source, heading.offset);
        let tag_start = heading.tags.map_or(line_end, |(start, _)| start);
        super::provenance::hidden_if::<MAPPED>(
            &mut self.line_provenance,
            head.len(),
            heading.title.1..tag_start,
        );
        if let Some((start, end)) = heading.tags {
            super::provenance::decoration_if::<MAPPED>(&mut head, &mut self.line_provenance, "  ");
            if color {
                super::provenance::appearance_if::<MAPPED>(
                    &mut head,
                    &mut self.line_provenance,
                    "\x1b[0m",
                );
                super::provenance::appearance_if::<MAPPED>(
                    &mut head,
                    &mut self.line_provenance,
                    ORG_TAG_COLOR.ansi,
                );
            }
            super::provenance::copy_if::<MAPPED>(
                &mut head,
                &mut self.line_provenance,
                &source[start..end],
                start,
            );
            if color {
                super::provenance::appearance_if::<MAPPED>(
                    &mut head,
                    &mut self.line_provenance,
                    "\x1b[0m",
                );
            }
        }
        super::provenance::hidden_if::<MAPPED>(
            &mut self.line_provenance,
            head.len(),
            heading.tags.map_or(tag_start, |(_, end)| end)..line_end,
        );
        if let Some(fold) = fold {
            super::provenance::decoration_if::<MAPPED>(
                &mut head,
                &mut self.line_provenance,
                fold.mark(),
            );
        }
        self.headings.push(FusedHeading {
            row: self.rows(),
            offset: heading.offset,
            level,
            title: heading.title,
        });
        self.rows.row_limit = self.remaining_rows();
        let count = push_formatted::<MAPPED, KEEP_CLASSIFIED>(
            &mut self.text,
            &mut self.rows,
            &head,
            ctx.width,
            false,
            color,
            style,
            Some(&head[..title_offset]),
            super::FormattedPlacement::Left,
            Some((
                ctx.source,
                &self.line_provenance,
                &mut self.provenance,
                Some(super::FormattedRecipe {
                    joined: &mut self.paragraph.joined,
                    layout: &mut self.paragraph.layout,
                    prefix: 0,
                }),
            )),
        );
        self.push_rows(line_no, count);
        self.head = head;
        Ok(())
    }

    /// One text line: a paragraph's, a list item's or a line drawn on its
    /// own (comments, fixed width, indented text), as the reference loop
    /// decides.
    fn render_text_line(
        &mut self,
        ctx: &Ctx<'_>,
        offset: usize,
        line: &str,
        line_no: usize,
        current_level: usize,
    ) -> Result<()> {
        let color = ctx.color;
        let fill_width = ctx.fill_width;
        let trimmed = line.trim_start();
        let break_marker = explicit_paragraph_break(line, false);
        let style = if starts_ascii_ci(trimmed, "#+results:")
            || ctx.show_drawers && trimmed.starts_with("#+")
        {
            faces::ORG_META_LINE.ansi
        } else if trimmed.starts_with("# ") || line.trim() == "#" {
            ORG_COMMENT_COLOR.ansi
        } else if line.starts_with(": ") {
            faces::ORG_CODE.ansi
        } else {
            ""
        };
        self.line_provenance.clear();
        let mut text = std::mem::take(&mut self.line);
        text.clear();
        self.styles.clear();
        let rendered = if starts_ascii_ci(trimmed, "#+results:")
            || ctx.show_drawers && trimmed.starts_with("#+")
        {
            super::provenance::copy_if::<MAPPED>(
                &mut text,
                &mut self.line_provenance,
                line,
                offset,
            );
            Ok(())
        } else {
            self.inline(ctx, &mut text, offset, offset + line.len() - break_marker)
        };
        if let Err(error) = rendered {
            self.line = text;
            return Err(error);
        }
        // Only a source list item gets a bullet glyph (a code span holding
        // `- ` is text); plain rows keep the bullet as typed.
        if !ctx.layout.decorations.is_plain() && list_marker(line, false).is_some() {
            super::prettify_list_bullet(
                &mut text,
                color,
                &ctx.rules.bullets,
                &mut self.line_provenance,
            );
        }
        if text.trim().is_empty() {
            self.flush(fill_width);
            if self.row_limit_reached() {
                self.line = text;
                return Ok(());
            }
            self.blank_count += 1;
            if self.blank_count <= 1 && !self.text.is_empty() {
                let proved = !MAPPED
                    || super::conversion::Conversion::validates(
                        &text,
                        &self.line_provenance,
                        ctx.source,
                        0,
                    );
                if proved {
                    // Discarding proved whitespace hides its source; it does
                    // not create a copied-empty stop for a nonempty line.
                    for run in &mut self.line_provenance {
                        if run.kind.has_source() {
                            if !(run.kind == super::provenance::Kind::Copied
                                && run.rendered.is_empty()
                                && run.source.is_empty())
                            {
                                run.kind = super::provenance::Kind::Hidden;
                            }
                            run.rendered = 0..0;
                        }
                    }
                    self.line_provenance.retain(|run| run.kind.has_source());
                    self.push_blank_row(ctx.source, line_no, fill_width);
                } else {
                    // A rejected producer remains unavailable even though
                    // its discarded output happens to look like a blank row.
                    self.text.push('\n');
                    self.push_rows(line_no, 1);
                }
            }
            self.line = text;
            return Ok(());
        }
        self.blank_count = 0;
        self.last_visible_was_table = false;
        let marker = list_marker(line, false);
        let list_continuation = marker.is_none()
            && style.is_empty()
            && !text.starts_with('|')
            && !text.starts_with('>')
            && !text.starts_with("---")
            && !(trimmed.starts_with("#+")
                || trimmed.starts_with(": ")
                || trimmed == ":"
                || trimmed.starts_with("-----"))
            && self
                .paragraph
                .list_continuation_indent
                .is_some_and(|needed| indent_of(line) >= needed);
        let hard_break = break_marker > 0;
        let normal_paragraph = style.is_empty()
            && !text.starts_with(' ')
            && !text.starts_with("– ")
            && !text.starts_with("➤ ")
            && !text.starts_with("• ")
            && !text.starts_with('|')
            && !text.starts_with('>')
            && !text.starts_with("---")
            && !looks_like_numbered_list(line);
        if let Some((source_indent, continuation)) = marker.filter(|_| style.is_empty()) {
            if ctx.folded_item {
                super::provenance::decoration_if::<MAPPED>(
                    &mut text,
                    &mut self.line_provenance,
                    Fold::Subtree.mark(),
                );
            }
            self.flush(fill_width);
            if self.row_limit_reached() {
                self.line = text;
                return Ok(());
            }
            self.paragraph.append_mapped(
                &text,
                ctx.source,
                line_no,
                ctx.layout.body_indent(current_level) + source_indent,
                &self.line_provenance,
            );
            self.paragraph.list_continuation_indent = Some(continuation);
            if hard_break {
                self.flush(fill_width);
                if self.row_limit_reached() {
                    self.line = text;
                    return Ok(());
                }
                self.paragraph.list_continuation_indent = Some(continuation);
            }
        } else if list_continuation {
            let needed = self.paragraph.list_continuation_indent.unwrap_or(0);
            self.paragraph.append_mapped(
                &text,
                ctx.source,
                line_no,
                ctx.layout.body_indent(current_level) + needed,
                &self.line_provenance,
            );
            if hard_break {
                self.flush(fill_width);
                if self.row_limit_reached() {
                    self.line = text;
                    return Ok(());
                }
                self.paragraph.list_continuation_indent = Some(needed);
            }
        } else if normal_paragraph {
            if self.paragraph.list_continuation_indent.is_some() {
                self.flush(fill_width);
                if self.row_limit_reached() {
                    self.line = text;
                    return Ok(());
                }
            }
            self.paragraph.append_mapped(
                &text,
                ctx.source,
                line_no,
                ctx.layout.body_indent(current_level),
                &self.line_provenance,
            );
            if hard_break {
                self.flush(fill_width);
                if self.row_limit_reached() {
                    self.line = text;
                    return Ok(());
                }
            }
        } else {
            self.flush(fill_width);
            if self.row_limit_reached() {
                self.line = text;
                return Ok(());
            }
            let mut head = std::mem::take(&mut self.head);
            head.clear();
            let indent = ctx.layout.body_indent(current_level);
            let text_start = head.len() + indent;
            for run in &mut self.line_provenance {
                run.rendered.start += text_start;
                run.rendered.end += text_start;
            }
            push_spaces(&mut head, indent);
            if MAPPED && indent > 0 {
                self.line_provenance.insert(
                    0,
                    super::provenance::Run {
                        kind: super::provenance::Kind::Decoration,
                        rendered: 0..indent,
                        source: 0..0,
                    },
                );
            }
            head.push_str(&text);
            self.rows.row_limit = self.remaining_rows();
            let count = push_formatted::<MAPPED, KEEP_CLASSIFIED>(
                &mut self.text,
                &mut self.rows,
                &head,
                fill_width,
                false,
                color,
                style,
                None,
                super::FormattedPlacement::Left,
                Some((
                    ctx.source,
                    &self.line_provenance,
                    &mut self.provenance,
                    Some(super::FormattedRecipe {
                        joined: &mut self.paragraph.joined,
                        layout: &mut self.paragraph.layout,
                        prefix: indent,
                    }),
                )),
            );
            self.push_rows(line_no, count);
            self.head = head;
        }
        self.line = text;
        Ok(())
    }

    fn render_drawer(
        &mut self,
        ctx: &Ctx<'_>,
        start: usize,
        after: usize,
        mut line_no: usize,
        level: usize,
    ) -> Result<usize> {
        if self.fold_inside(start + 1, after) {
            return unsupported(start, "fold inside drawer");
        }
        let (opener_end, _) = line_bounds(ctx.source, start);
        let opener = ctx.source[start..opener_end].trim();
        let drawer = super::DrawerRange {
            start,
            end: after,
            properties: opener.eq_ignore_ascii_case(":PROPERTIES:"),
            logbook: opener.eq_ignore_ascii_case(":LOGBOOK:"),
        };
        let mut at = start;
        let folded = ctx.folded.get(start) == Some(Fold::Drawer);
        while at < after {
            let (end, next) = line_bounds(ctx.source, at);
            let line = ctx.source[at..end].trim_end_matches('\r');
            let mut text = std::mem::take(&mut self.line);
            text.clear();
            self.styles.clear();
            self.line_provenance.clear();
            let result = super::render_drawer_line_into::<MAPPED, _>(
                line,
                at,
                drawer,
                ctx.color,
                &mut text,
                &mut self.line_provenance,
                |(value, offset), base, out, runs| {
                    super::render_drawer_value_into::<MAPPED, _>(
                        (value, offset),
                        base,
                        out,
                        runs,
                        |text, from, out, runs| {
                            let link_ctx = Ctx {
                                layout: ctx.layout.with_decorations(super::Decorations::Terminal),
                                ..*ctx
                            };
                            link_labels::<MAPPED>(
                                out,
                                &link_ctx,
                                &[],
                                &mut self.styles,
                                &mut self.drawn,
                                runs,
                                from,
                                text,
                            )
                        },
                    )
                },
            );
            if let Err(error) = result {
                self.line = text;
                return Err(error);
            }
            if self.row_limit_reached() {
                self.line = text;
                at = next;
                if at < after {
                    line_no += 1;
                }
                continue;
            }
            if folded {
                super::provenance::decoration_if::<MAPPED>(
                    &mut text,
                    &mut self.line_provenance,
                    Fold::Drawer.mark(),
                );
            }
            let mut head = std::mem::take(&mut self.head);
            head.clear();
            let indent = ctx.layout.body_indent(level);
            for run in &mut self.line_provenance {
                run.rendered.start += indent;
                run.rendered.end += indent;
            }
            push_spaces(&mut head, indent);
            if MAPPED && indent > 0 {
                self.line_provenance.insert(
                    0,
                    super::provenance::Run {
                        kind: super::provenance::Kind::Decoration,
                        rendered: 0..indent,
                        source: 0..0,
                    },
                );
            }
            head.push_str(&text);
            self.rows.row_limit = self.remaining_rows();
            let count = push_formatted::<MAPPED, KEEP_CLASSIFIED>(
                &mut self.text,
                &mut self.rows,
                &head,
                ctx.width,
                false,
                ctx.color,
                "",
                None,
                super::FormattedPlacement::Left,
                Some((
                    ctx.source,
                    &self.line_provenance,
                    &mut self.provenance,
                    Some(super::FormattedRecipe {
                        joined: &mut self.paragraph.joined,
                        layout: &mut self.paragraph.layout,
                        prefix: indent,
                    }),
                )),
            );
            self.push_rows(line_no, count);
            self.head = head;
            self.line = text;
            self.blank_count = 0;
            self.last_visible_was_table = false;
            if folded {
                return Ok(line_no + newlines(&ctx.source[next..after]));
            }
            at = next;
            if at < after {
                line_no += 1;
            }
        }
        Ok(line_no)
    }

    /// Center blocks use the ordinary inline and table converters; only
    /// their row placement changes. CLOCK visibility shares the ordinary classifier;
    /// other nested element semantics remain unproved.
    fn render_center(
        &mut self,
        ctx: &Ctx<'_>,
        start: usize,
        end: usize,
        after: usize,
        line_no: usize,
    ) -> Result<usize> {
        // Drawer visibility is frame-constant; specialize the one loop once.
        if ctx.show_drawers {
            self.render_center_with::<false>(ctx, start, end, after, line_no)
        } else {
            self.render_center_with::<true>(ctx, start, end, after, line_no)
        }
    }

    fn render_center_with<const HIDE_CLOCK: bool>(
        &mut self,
        ctx: &Ctx<'_>,
        start: usize,
        end: usize,
        after: usize,
        mut line_no: usize,
    ) -> Result<usize> {
        if self.fold_inside(start, after) {
            return unsupported(start, "fold inside center block");
        }
        let centered = Ctx {
            centered: true,
            ..*ctx
        };
        self.last_visible_was_table = false;
        self.blank_count = 0;
        let mut offset = start;
        while offset < end {
            let (stop, next) = line_bounds(ctx.source, offset);
            let line = ctx.source[offset..stop].trim_end_matches('\r');
            let stop = offset + line.len();
            let trimmed = line.trim_start();
            line_no += 1;
            if HIDE_CLOCK && clock_line(ctx.source, offset, stop) {
                let skip_to = skip_blank_lines(ctx.source, next).min(end);
                line_no += newlines(&ctx.source[next..skip_to]);
                offset = skip_to;
                continue;
            }
            if trimmed.starts_with("#+")
                || trimmed.starts_with("\\begin{")
                || drawer_begin(trimmed)
                || trimmed.starts_with("[fn:")
            {
                return unsupported(offset, "nested center element");
            }
            if trimmed.starts_with('|') {
                let (next_table, count) = self.render_table(&centered, offset, line_no, 0)?;
                if next_table > end {
                    return unsupported(offset, "center table boundary");
                }
                line_no += count - 1;
                offset = next_table;
                continue;
            }
            let mut link_at = 0;
            while let Some(relative) = find_pair(&line[link_at..], *b"[[") {
                let at = link_at + relative;
                let Some(close) = link_close(&line[at + 2..]) else {
                    return unsupported(offset + at, "unclosed center link");
                };
                link_at = at + 2 + close + 2;
            }
            if self.row_limit_reached() {
                offset = next;
                continue;
            }
            self.spans.clear();
            self.gaps.clear();
            self.masked.clear();
            let leading = line.len() - trimmed.len();
            self.objects(ctx, offset + leading, stop, 0)?;
            self.backtick_spans(ctx)?;
            let mut text = std::mem::take(&mut self.line);
            text.clear();
            let rendered = self.inline(ctx, &mut text, offset + leading, stop);
            if let Err(error) = rendered {
                self.line = text;
                return Err(error);
            }
            if text.trim().is_empty() {
                text.clear();
                self.line_provenance.clear();
                super::provenance::blank_if::<MAPPED>(&mut self.line_provenance, 0, offset..stop);
            }
            let placement = super::FormattedPlacement::Centered {
                frame_width: if ctx.layout.decorations.is_plain() {
                    0
                } else {
                    ctx.width
                },
            };
            self.rows.row_limit = self.remaining_rows();
            let count = push_formatted::<MAPPED, KEEP_CLASSIFIED>(
                &mut self.text,
                &mut self.rows,
                &text,
                ctx.fill_width,
                false,
                ctx.color,
                "",
                None,
                placement,
                Some((
                    ctx.source,
                    &self.line_provenance,
                    &mut self.provenance,
                    Some(super::FormattedRecipe {
                        joined: &mut self.paragraph.joined,
                        layout: &mut self.paragraph.layout,
                        prefix: 0,
                    }),
                )),
            );
            self.push_rows(line_no, count);
            self.line = text;
            offset = next;
        }
        line_no += newlines(&ctx.source[end..after]);
        Ok(line_no)
    }

    /// A table group from its first line at `start`: the lines from there
    /// that start with `|`. Each cell is rendered once into the table arena
    /// and measured as it is written; once the column widths are fitted, the
    /// rows are wrapped from the arena. The widths need every row before
    /// the first is drawn, so this is the one place the pass reads ahead,
    /// and it reads the cells' rendered text, not the source, a second time.
    /// Returns the offset after the group and its line count.
    fn render_table(
        &mut self,
        ctx: &Ctx<'_>,
        start: usize,
        first_line: usize,
        current_level: usize,
    ) -> Result<(usize, usize)> {
        let mut table = std::mem::take(&mut self.table);
        let result = self.render_table_in(ctx, &mut table, start, first_line, current_level);
        self.table = table;
        result
    }

    fn render_table_in(
        &mut self,
        ctx: &Ctx<'_>,
        table: &mut TableArena,
        start: usize,
        first_line: usize,
        current_level: usize,
    ) -> Result<(usize, usize)> {
        let source = ctx.source;
        let color = ctx.color;
        let base = self.conversions.as_ref().map_or(0, |(_, base)| *base);
        table.cells.clear();
        table.conversion.clear();
        table.joined.clear();
        table.cell_recs.clear();
        table.lines.clear();
        table.widths.clear();
        table.mins.clear();
        table.drawn.clear();
        table.cell_drawn.clear();
        let mut at = start;
        let mut line_no = first_line;
        while at < source.len() {
            let (end, next) = line_bounds(source, at);
            let line = source[at..end].trim_end_matches('\r');
            if !line.trim_start().starts_with('|') {
                break;
            }
            let trimmed = line.trim();
            let rule = trimmed.starts_with("|-");
            if !rule && !trimmed.ends_with('|') {
                return unsupported(at, "table line without a closing bar");
            }
            let first_cell = table.cell_recs.len();
            let cells = !rule && trimmed.len() >= 2;
            if cells {
                let inner = &trimmed[1..trimmed.len() - 1];
                let mut cell_offset = at + line.find('|').unwrap_or(0) + 1;
                for (index, cell) in inner.split('|').enumerate() {
                    let lead = cell.len() - cell.trim_start().len();
                    let content = cell.trim();
                    if content.contains('\t') {
                        return unsupported(cell_offset, "tab in a table cell");
                    }
                    let from = cell_offset + lead;
                    let to = from + content.len();
                    // Each cell is its own scope, as orgize parses it.
                    self.spans.clear();
                    self.gaps.clear();
                    self.masked.clear();
                    self.objects(ctx, from, to, 0)?;
                    self.styles.clear();
                    let written = table.cells.len();
                    let drawn_before = self.drawn.len();
                    self.inline(ctx, &mut table.cells, from, to)?;
                    if MAPPED {
                        if table.joined.enabled() {
                            table.conversion.clear();
                        }
                        let operations = table.conversion.append(
                            &table.cells,
                            &self.line_provenance,
                            written..table.cells.len(),
                            ctx.source,
                            0,
                        );
                        if let Some(operations) = operations {
                            table.cells.truncate(written);
                            if table.joined.enabled() && !operations.is_empty() {
                                let segment = table.joined.admit(&table.conversion, written);
                                segment.write_at(ctx.source, base, operations, &mut table.cells);
                            } else {
                                table
                                    .conversion
                                    .write(ctx.source, operations, &mut table.cells);
                            }
                        } else {
                            table.conversion.reject();
                        }
                    }
                    // The cell's links wait for its rows (`take_cell_drawn`).
                    let cell_drawn = table.drawn.len();
                    if self.drawn.len() > drawn_before {
                        table.drawn.extend(self.drawn.drain(drawn_before..));
                    }
                    table.cell_drawn.push((cell_drawn, table.drawn.len()));
                    let text = &table.cells[written..];
                    let width = visible_width(text);
                    let min = super::table::longest_word_width(text);
                    let number = content.bytes().any(|byte| byte.is_ascii_digit())
                        && content.chars().all(|ch| {
                            ch.is_ascii_digit() || matches!(ch, '.' | '-' | '+' | ',' | '%')
                        });
                    if table.widths.len() <= index {
                        table.widths.push(0);
                        table.mins.push(0);
                    }
                    table.widths[index] = table.widths[index].max(width);
                    table.mins[index] = table.mins[index].max(min);
                    table
                        .cell_recs
                        .push((written, table.cells.len(), width, min, number));
                    cell_offset += cell.len() + 1;
                }
            }
            table.lines.push((
                at,
                line_no,
                first_cell,
                table.cell_recs.len() - first_cell,
                cells,
            ));
            line_no += 1;
            at = next;
        }
        if self.row_limit_reached() {
            return Ok((at, line_no - first_line));
        }
        let indent = if ctx.centered && !ctx.layout.decorations.is_plain() {
            2
        } else {
            self.heading_level.map_or(2, |level| level + 2)
        };
        let available = if ctx.centered && !ctx.layout.decorations.is_plain() {
            ctx.width.saturating_mul(8) / 10
        } else {
            ctx.width
        };
        let clipped = super::table::layout_table_widths(
            &mut table.widths,
            &table.mins,
            available.saturating_sub(indent),
            ctx.clip_width
                .saturating_sub(if ctx.layout.decorations.is_plain() {
                    0
                } else {
                    indent
                }),
            ctx.centered && !ctx.layout.decorations.is_plain(),
        );
        if self.last_visible_was_table && !self.text.ends_with("\n\n") {
            super::push_source_free_row::<MAPPED, KEEP_CLASSIFIED>(
                &mut self.text,
                &mut self.provenance,
                &mut self.paragraph.layout,
                source,
            );
            self.first_lines.push(None);
            self.last_lines.push(None);
        }
        self.last_visible_was_table = true;
        self.blank_count = 0;
        let plain = ctx.layout.decorations.is_plain();
        let border = if color {
            faces::ORG_TABLE_BORDER.ansi
        } else {
            ""
        };
        let row_width = 3 + table.widths.iter().map(|width| width + 3).sum::<usize>();
        let placement = if ctx.centered {
            ctx.width.saturating_sub(row_width) / 2
        } else {
            current_level
        };
        for index in 0..table.lines.len() {
            if self.row_limit_reached() {
                break;
            }
            let (_, number, first_cell, count, cells) = table.lines[index];
            if !cells {
                let row_start = self.text.len();
                let first_run = self.provenance.len();
                let checkpoint = self.paragraph.layout.checkpoint();
                let first_drawn = self.drawn.len();
                if !plain {
                    super::provenance::decoration_spaces_if::<MAPPED>(
                        &mut self.text,
                        &mut self.provenance,
                        placement,
                    );
                    super::provenance::decoration_if::<MAPPED>(
                        &mut self.text,
                        &mut self.provenance,
                        "  ",
                    );
                }
                super::provenance::appearance_if::<MAPPED>(
                    &mut self.text,
                    &mut self.provenance,
                    border,
                );
                super::provenance::decoration_if::<MAPPED>(
                    &mut self.text,
                    &mut self.provenance,
                    if plain { "|" } else { "├" },
                );
                for (column, width) in table.widths.iter().enumerate() {
                    if column > 0 {
                        super::provenance::decoration_if::<MAPPED>(
                            &mut self.text,
                            &mut self.provenance,
                            if plain { "+" } else { "┼" },
                        );
                    }
                    super::provenance::decoration_repeat_if::<MAPPED>(
                        &mut self.text,
                        &mut self.provenance,
                        if plain { "-" } else { "─" },
                        width + 2,
                    );
                }
                super::provenance::decoration_if::<MAPPED>(
                    &mut self.text,
                    &mut self.provenance,
                    if plain { "|" } else { "┤" },
                );
                if color {
                    super::provenance::appearance_if::<MAPPED>(
                        &mut self.text,
                        &mut self.provenance,
                        "\x1b[0m",
                    );
                }
                let was_clipped = clipped
                    && super::table::clip_table_row::<MAPPED>(
                        &mut self.text,
                        &mut self.provenance,
                        (first_run, row_start),
                        ctx.clip_width,
                        &mut self.drawn,
                        first_drawn,
                        color,
                    );
                if was_clipped {
                    self.paragraph.layout.rollback(checkpoint);
                }
                super::provenance::decoration_if::<MAPPED>(
                    &mut self.text,
                    &mut self.provenance,
                    "\n",
                );
                self.paragraph.layout.publish_row::<KEEP_CLASSIFIED>(
                    &self.text,
                    &mut self.provenance,
                    row_start..self.text.len(),
                    first_run,
                    checkpoint,
                    source,
                );
                self.push_rows(number, 1);
                continue;
            }
            table.visual.clear();
            table.visual_provenance.clear();
            table.visual_rows.clear();
            table.column_rows.clear();
            if !table.drawn.is_empty() {
                table.drawn_next.clear();
                table.drawn_next.resize(count, 0);
            }
            let mut height = 1;
            for column in 0..table.widths.len() {
                let (from, to, width) = if column < count {
                    let cell = table.cell_recs[first_cell + column];
                    (cell.0, cell.1, cell.2)
                } else {
                    (0, 0, 0)
                };
                table.column_rows.push(table.visual_rows.len());
                let fits =
                    width <= table.widths[column] && copy_cell::<MAPPED>(table, from, to, column);
                if !fits {
                    height = height.max(wrap_cell::<MAPPED>(
                        table,
                        from,
                        to,
                        table.widths[column],
                        column,
                        self.remaining_rows(),
                    ));
                }
            }
            for visual in 0..height {
                if self.row_limit_reached() {
                    break;
                }
                let layout_checkpoint = self.paragraph.layout.checkpoint();
                let row_start = self.text.len();
                let first_run = self.provenance.len();
                let first_drawn = self.drawn.len();
                if plain {
                    // Table rows start at the margin.
                } else if visual == 0 {
                    super::provenance::decoration_spaces_if::<MAPPED>(
                        &mut self.text,
                        &mut self.provenance,
                        placement,
                    );
                    super::provenance::decoration_if::<MAPPED>(
                        &mut self.text,
                        &mut self.provenance,
                        "  ",
                    );
                } else if color {
                    super::provenance::decoration_spaces_if::<MAPPED>(
                        &mut self.text,
                        &mut self.provenance,
                        placement,
                    );
                    super::provenance::appearance_if::<MAPPED>(
                        &mut self.text,
                        &mut self.provenance,
                        faces::LINE_WRAP_CONTINUATION.ansi,
                    );
                    super::provenance::decoration_if::<MAPPED>(
                        &mut self.text,
                        &mut self.provenance,
                        "↪",
                    );
                    super::provenance::appearance_if::<MAPPED>(
                        &mut self.text,
                        &mut self.provenance,
                        "\x1b[0m",
                    );
                    super::provenance::decoration_if::<MAPPED>(
                        &mut self.text,
                        &mut self.provenance,
                        " ",
                    );
                } else {
                    super::provenance::decoration_spaces_if::<MAPPED>(
                        &mut self.text,
                        &mut self.provenance,
                        placement,
                    );
                    super::provenance::decoration_if::<MAPPED>(
                        &mut self.text,
                        &mut self.provenance,
                        "↪ ",
                    );
                }
                self.push_table_border(color, plain);
                for column in 0..table.widths.len() {
                    let first = table.column_rows[column];
                    let last = table
                        .column_rows
                        .get(column + 1)
                        .copied()
                        .unwrap_or(table.visual_rows.len());
                    let row = table.visual_rows[first..last].get(visual);
                    let (text, shown) =
                        row.map_or(("", 0), |row| (&table.visual[row.1..row.2], row.3));
                    let padding = table.widths[column].saturating_sub(shown);
                    let number = column < count && table.cell_recs[first_cell + column].4;
                    if column < count && !table.drawn.is_empty() {
                        let (from, to) = table.cell_drawn[first_cell + column];
                        take_cell_drawn(
                            text,
                            &table.drawn[from..to],
                            &mut table.drawn_next[column],
                            &mut self.drawn,
                        );
                    }
                    super::provenance::decoration_if::<MAPPED>(
                        &mut self.text,
                        &mut self.provenance,
                        " ",
                    );
                    if number {
                        super::provenance::decoration_spaces_if::<MAPPED>(
                            &mut self.text,
                            &mut self.provenance,
                            padding,
                        );
                    }
                    if MAPPED {
                        if let Some(row) = row {
                            if table.joined.enabled() {
                                let start = self.text.len();
                                let first = table.joined.capture_window(
                                    &table.visual_provenance,
                                    row.1..row.2,
                                    start,
                                    &mut self.paragraph.layout,
                                );
                                let _ = first;
                                table.joined.compose_window_classified(
                                    &table.visual_provenance,
                                    row.1..row.2,
                                    start,
                                    &mut self.provenance,
                                );
                            } else {
                                table.conversion.compose_window_classified(
                                    &table.visual_provenance,
                                    row.1..row.2,
                                    self.text.len(),
                                    &mut self.provenance,
                                );
                            }
                        }
                    }
                    self.text.push_str(text);
                    if !number {
                        super::provenance::decoration_spaces_if::<MAPPED>(
                            &mut self.text,
                            &mut self.provenance,
                            padding,
                        );
                    }
                    super::provenance::decoration_if::<MAPPED>(
                        &mut self.text,
                        &mut self.provenance,
                        " ",
                    );
                    self.push_table_border(color, plain);
                }
                let was_clipped = clipped
                    && super::table::clip_table_row::<MAPPED>(
                        &mut self.text,
                        &mut self.provenance,
                        (first_run, row_start),
                        ctx.clip_width,
                        &mut self.drawn,
                        first_drawn,
                        color,
                    );
                if was_clipped {
                    self.paragraph.layout.rollback(layout_checkpoint);
                }
                super::provenance::decoration_if::<MAPPED>(
                    &mut self.text,
                    &mut self.provenance,
                    "\n",
                );
                self.paragraph.layout.publish_row::<KEEP_CLASSIFIED>(
                    &self.text,
                    &mut self.provenance,
                    row_start..self.text.len(),
                    first_run,
                    layout_checkpoint,
                    source,
                );
                self.push_rows(number, 1);
            }
        }
        Ok((at, line_no - first_line))
    }

    fn push_table_border(&mut self, color: bool, plain: bool) {
        if color {
            super::provenance::appearance_if::<MAPPED>(
                &mut self.text,
                &mut self.provenance,
                faces::ORG_TABLE_BORDER.ansi,
            );
            super::provenance::decoration_if::<MAPPED>(&mut self.text, &mut self.provenance, "│");
            super::provenance::appearance_if::<MAPPED>(
                &mut self.text,
                &mut self.provenance,
                "\x1b[0m",
            );
        } else if plain {
            super::provenance::decoration_if::<MAPPED>(&mut self.text, &mut self.provenance, "|");
        } else {
            super::provenance::decoration_if::<MAPPED>(&mut self.text, &mut self.provenance, "│");
        }
    }

    /// A block from its `#+begin_` line at `begin` to its `#+end_` line at
    /// `end_line`, framed as `CodeBlock` frames it without syntax colour.
    /// Returns the number of the block's last line.
    fn render_block(
        &mut self,
        ctx: &Ctx<'_>,
        begin: usize,
        end_line: usize,
        after: usize,
        mut line_no: usize,
        current_level: usize,
    ) -> Result<usize> {
        let source = ctx.source;
        let color = ctx.color;
        let (begin_end, first_content) = line_bounds(source, begin);
        let begin_line = source[begin..begin_end].trim_end_matches('\r');
        let trimmed = begin_line.trim_start();
        let kind = trimmed[8..].split_whitespace().next().unwrap_or("example");
        let qualifier = begin_line.split_whitespace().nth(1);
        let is = |name: &str| kind.eq_ignore_ascii_case(name);
        if !kind.is_ascii() {
            return unsupported(begin, "non-ASCII block kind");
        }
        if ctx.highlight && !ctx.layout.decorations.is_plain() {
            return unsupported(begin, "block highlighted in the render");
        }
        let folded = ctx.folded.get(begin) == Some(Fold::Block);
        if !folded && self.fold_inside(first_content, after) {
            return unsupported(begin, "fold inside block");
        }
        // Greater blocks classify CLOCK lines using the shared bounded scanner.
        // Nested drawers and keywords remain on reference fallback.
        let greater = !(is("src") || is("example") || is("export") || is("comment") || is("verse"));
        let indent = ctx.layout.body_indent(current_level);
        if folded && ctx.layout.decorations.is_plain() {
            let shown = begin_line.trim();
            self.plain_row_suffix(
                source,
                indent,
                shown,
                begin + shown.as_ptr() as usize - begin_line.as_ptr() as usize,
                line_no,
                Fold::Block.mark(),
            );
            return Ok(line_no + newlines(&source[first_content..after]));
        }
        if ctx.layout.decorations.is_plain() {
            return self.render_plain_block(
                ctx,
                (begin, first_content, end_line),
                greater,
                indent,
                line_no,
            );
        }
        let mark = if folded { Fold::Block.mark() } else { "" };
        let block_width = ctx
            .width
            .saturating_sub(indent + visible_width(mark))
            .max(8);
        // Header: `╭─ label ───╮`.
        let recipes = MAPPED && self.paragraph.joined.enabled();
        let checkpoint = self.paragraph.layout.checkpoint();
        let row_start = self.text.len();
        let first_run = self.provenance.len();
        super::provenance::decoration_spaces_if::<MAPPED>(
            &mut self.text,
            &mut self.provenance,
            indent,
        );
        if color {
            super::provenance::appearance_if::<MAPPED>(
                &mut self.text,
                &mut self.provenance,
                FRAME_BG.ansi,
            );
            super::provenance::appearance_if::<MAPPED>(
                &mut self.text,
                &mut self.provenance,
                FRAME_COLOR.ansi,
            );
        }
        super::provenance::decoration_if::<MAPPED>(&mut self.text, &mut self.provenance, "╭─");
        let label_start = self.text.len();
        self.head.clear();
        self.head.push(' ');
        let label = if is("src") || is("export") {
            qualifier.unwrap_or(kind)
        } else {
            kind
        };
        let lower = qualifier.is_none() || !(is("src") || is("export"));
        self.head.push_str(label);
        if lower {
            self.head.make_ascii_lowercase();
        }
        if !(is("src") || is("export")) {
            if let Some(language) = qualifier {
                self.head.push(' ');
                self.head.push_str(language);
            }
        }
        self.head.push(' ');
        super::code::block_label_mapped::<MAPPED>(
            &self.head,
            Some((begin_line, begin)),
            &mut self.line,
            &mut self.line_provenance,
        );
        if recipes {
            self.paragraph.joined.admit_fragment_at(
                &self.line,
                &self.line_provenance,
                begin_line,
                begin,
                0,
            );
        }
        let end = self
            .line
            .char_indices()
            .nth(block_width.saturating_sub(4))
            .map_or(self.line.len(), |(at, _)| at);
        if MAPPED {
            super::provenance::compose_classified(
                &mut self.provenance,
                &[super::provenance::Run {
                    kind: super::provenance::Kind::Copied,
                    rendered: label_start..label_start + end,
                    source: 0..end,
                }],
                &self.line_provenance,
            );
        }
        if recipes {
            self.paragraph.joined.capture(
                &[super::provenance::Run {
                    kind: super::provenance::Kind::Copied,
                    rendered: label_start..label_start + end,
                    source: 0..end,
                }],
                &mut self.paragraph.layout,
            );
        }
        self.text.push_str(&self.line[..end]);
        let label_width = visible_width(&self.text[label_start..]);
        super::provenance::decoration_repeat_if::<MAPPED>(
            &mut self.text,
            &mut self.provenance,
            "─",
            block_width.saturating_sub(3 + label_width),
        );
        super::provenance::decoration_if::<MAPPED>(&mut self.text, &mut self.provenance, "╮");
        if color {
            super::provenance::appearance_if::<MAPPED>(
                &mut self.text,
                &mut self.provenance,
                "\x1b[0m",
            );
        }
        super::provenance::decoration_if::<MAPPED>(&mut self.text, &mut self.provenance, mark);
        super::provenance::decoration_if::<MAPPED>(&mut self.text, &mut self.provenance, "\n");
        if recipes {
            self.paragraph.layout.publish_row::<KEEP_CLASSIFIED>(
                &self.text,
                &mut self.provenance,
                row_start..self.text.len(),
                first_run,
                checkpoint,
                source,
            );
            self.paragraph.joined.clear();
        } else {
            super::conversion::Conversion::publish_row::<KEEP_CLASSIFIED>(
                &self.text,
                &mut self.provenance,
                row_start..self.text.len(),
                first_run,
                source,
                0,
            );
        }
        if qualifier.is_some() && color && !folded {
            self.code_blocks.push(CodeBlockSpan {
                start_row: self.rows(),
                end_row: 0,
                start_byte: begin,
                end_byte: 0,
                indent,
            });
        }
        self.push_rows(line_no, 1);
        if folded {
            return Ok(line_no + newlines(&source[first_content..after]));
        }
        // Choose visibility outside the line loop, including literal blocks.
        line_no = if !greater {
            self.render_block_contents::<false, false>(
                ctx,
                (first_content, end_line),
                (indent, block_width),
                line_no,
            )?
        } else if ctx.show_drawers {
            self.render_block_contents::<true, false>(
                ctx,
                (first_content, end_line),
                (indent, block_width),
                line_no,
            )?
        } else {
            self.render_block_contents::<true, true>(
                ctx,
                (first_content, end_line),
                (indent, block_width),
                line_no,
            )?
        };
        if self.row_limit_reached() {
            let rows = self.rows();
            if let Some(span) = self.code_blocks.last_mut() {
                if span.end_row == 0 {
                    span.end_row = rows;
                    span.end_byte = after;
                }
            }
            return Ok(line_no);
        }
        line_no += 1;
        let checkpoint = self.paragraph.layout.checkpoint();
        let row_start = self.text.len();
        let first_run = self.provenance.len();
        super::provenance::decoration_spaces_if::<MAPPED>(
            &mut self.text,
            &mut self.provenance,
            indent,
        );
        if color {
            super::provenance::appearance_if::<MAPPED>(
                &mut self.text,
                &mut self.provenance,
                FRAME_BG.ansi,
            );
            super::provenance::appearance_if::<MAPPED>(
                &mut self.text,
                &mut self.provenance,
                FRAME_COLOR.ansi,
            );
        }
        super::provenance::decoration_if::<MAPPED>(&mut self.text, &mut self.provenance, "╰");
        super::provenance::decoration_repeat_if::<MAPPED>(
            &mut self.text,
            &mut self.provenance,
            "─",
            block_width.saturating_sub(2),
        );
        super::provenance::decoration_if::<MAPPED>(&mut self.text, &mut self.provenance, "╯");
        if color {
            super::provenance::appearance_if::<MAPPED>(
                &mut self.text,
                &mut self.provenance,
                "\x1b[0m",
            );
        }
        super::provenance::decoration_if::<MAPPED>(&mut self.text, &mut self.provenance, "\n");
        if recipes {
            self.paragraph.layout.publish_row::<KEEP_CLASSIFIED>(
                &self.text,
                &mut self.provenance,
                row_start..self.text.len(),
                first_run,
                checkpoint,
                source,
            );
        } else {
            super::conversion::Conversion::publish_row::<KEEP_CLASSIFIED>(
                &self.text,
                &mut self.provenance,
                row_start..self.text.len(),
                first_run,
                source,
                0,
            );
        }
        self.push_rows(line_no, 1);
        if qualifier.is_some() && color {
            let rows = self.rows();
            if let Some(span) = self.code_blocks.last_mut() {
                span.end_row = rows;
                span.end_byte = after;
            }
        }
        Ok(line_no)
    }

    fn render_block_contents<const GREATER: bool, const HIDE_CLOCK: bool>(
        &mut self,
        ctx: &Ctx<'_>,
        (first_content, end_line): (usize, usize),
        (indent, block_width): (usize, usize),
        mut line_no: usize,
    ) -> Result<usize> {
        let source = ctx.source;
        let mut at = first_content;
        while at < end_line {
            let (end, next) = line_bounds(source, at);
            line_no += 1;
            let line = source[at..end].trim_end_matches('\r');
            if GREATER && (drawer_begin(line) || keyword_key(line).is_some()) {
                return unsupported(at, "element inside a greater block");
            }
            if HIDE_CLOCK && clock_line(source, at, end) {
                let skip_to = skip_blank_lines(source, next).min(end_line);
                line_no += newlines(&source[next..skip_to]);
                at = skip_to;
                continue;
            }
            self.block_content(ctx, at, line, indent, block_width, line_no)?;
            at = next;
        }
        Ok(line_no)
    }

    /// A block in plain rows, as the reference draws it: its `#+begin_`
    /// line, its lines as typed and unwrapped, its `#+end_` line. Returns
    /// the number of the block's last line.
    fn render_plain_block(
        &mut self,
        ctx: &Ctx<'_>,
        (begin, first_content, end_line): (usize, usize, usize),
        greater: bool,
        indent: usize,
        line_no: usize,
    ) -> Result<usize> {
        if !greater {
            self.render_plain_block_with::<false, false>(
                ctx,
                (begin, first_content, end_line),
                indent,
                line_no,
            )
        } else if ctx.show_drawers {
            self.render_plain_block_with::<true, false>(
                ctx,
                (begin, first_content, end_line),
                indent,
                line_no,
            )
        } else {
            self.render_plain_block_with::<true, true>(
                ctx,
                (begin, first_content, end_line),
                indent,
                line_no,
            )
        }
    }

    fn render_plain_block_with<const GREATER: bool, const HIDE_CLOCK: bool>(
        &mut self,
        ctx: &Ctx<'_>,
        (begin, first_content, end_line): (usize, usize, usize),
        indent: usize,
        mut line_no: usize,
    ) -> Result<usize> {
        let source = ctx.source;
        let (begin_end, _) = line_bounds(source, begin);
        let first = source[begin..begin_end].trim();
        self.plain_row(
            source,
            indent,
            first,
            begin + source[begin..begin_end].len() - source[begin..begin_end].trim_start().len(),
            line_no,
        );
        let mut at = first_content;
        while at < end_line {
            let (end, next) = line_bounds(source, at);
            line_no += 1;
            let line = source[at..end].trim_end();
            if GREATER && (drawer_begin(line) || keyword_key(line).is_some()) {
                return unsupported(at, "element inside a greater block");
            }
            if HIDE_CLOCK && clock_line(source, at, end) {
                let skip_to = skip_blank_lines(source, next).min(end_line);
                line_no += newlines(&source[next..skip_to]);
                at = skip_to;
                continue;
            }
            if !self.row_limit_reached() {
                self.plain_row(source, indent, line, at, line_no);
            }
            at = next;
        }
        if self.row_limit_reached() {
            return Ok(line_no);
        }
        line_no += 1;
        let (end, _) = line_bounds(source, end_line);
        let last = source[end_line..end].trim();
        self.plain_row(
            source,
            indent,
            last,
            end_line + source[end_line..end].len() - source[end_line..end].trim_start().len(),
            line_no,
        );
        Ok(line_no)
    }

    fn plain_row(&mut self, raw: &str, indent: usize, text: &str, source: usize, line_no: usize) {
        self.plain_row_suffix(raw, indent, text, source, line_no, "");
    }

    #[allow(clippy::too_many_arguments)] // Shared literal row adds only an explicit decoration suffix.
    fn plain_row_suffix(
        &mut self,
        raw: &str,
        indent: usize,
        text: &str,
        source: usize,
        line_no: usize,
        suffix: &str,
    ) {
        if MAPPED && self.paragraph.joined.enabled() {
            self.plain_row_with::<true>(raw, indent, text, source, line_no, suffix);
        } else {
            self.plain_row_with::<false>(raw, indent, text, source, line_no, suffix);
        }
    }

    #[allow(clippy::too_many_arguments)] // Source slice, row identity and explicit folded suffix.
    fn plain_row_with<const RECIPES: bool>(
        &mut self,
        raw: &str,
        indent: usize,
        text: &str,
        source: usize,
        line_no: usize,
        suffix: &str,
    ) {
        let checkpoint = self.paragraph.layout.checkpoint();
        if RECIPES {
            self.paragraph.joined.admit_fragment_at(
                text,
                &[super::provenance::Run {
                    kind: super::provenance::Kind::Copied,
                    rendered: 0..text.len(),
                    source: source..source + text.len(),
                }],
                text,
                source,
                0,
            );
        }
        let row_start = self.text.len();
        let first_run = self.provenance.len();
        super::provenance::decoration_spaces_if::<MAPPED>(
            &mut self.text,
            &mut self.provenance,
            indent,
        );
        if text.is_empty() {
            super::provenance::blank_if::<MAPPED>(
                &mut self.provenance,
                self.text.len(),
                source..source,
            );
        }
        if RECIPES {
            self.paragraph.joined.capture(
                &[super::provenance::Run {
                    kind: super::provenance::Kind::Copied,
                    rendered: self.text.len()..self.text.len() + text.len(),
                    source: 0..text.len(),
                }],
                &mut self.paragraph.layout,
            );
        }
        super::provenance::copy_if::<MAPPED>(&mut self.text, &mut self.provenance, text, source);
        super::provenance::decoration_if::<MAPPED>(&mut self.text, &mut self.provenance, suffix);
        super::provenance::decoration_if::<MAPPED>(&mut self.text, &mut self.provenance, "\n");
        if RECIPES {
            self.paragraph.layout.publish_row::<KEEP_CLASSIFIED>(
                &self.text,
                &mut self.provenance,
                row_start..self.text.len(),
                first_run,
                checkpoint,
                raw,
            );
            self.paragraph.joined.clear();
        } else {
            super::conversion::Conversion::publish_row::<KEEP_CLASSIFIED>(
                &self.text,
                &mut self.provenance,
                row_start..self.text.len(),
                first_run,
                raw,
                0,
            );
        }
        self.push_rows(line_no, 1);
    }

    /// One content line of a block, wrapped at the frame with the wrap
    /// sigil, as `CodeBlock::content` writes it without syntax colour.
    fn block_content(
        &mut self,
        ctx: &Ctx<'_>,
        offset: usize,
        line: &str,
        indent: usize,
        block_width: usize,
        line_no: usize,
    ) -> Result<()> {
        let color = ctx.color;
        if line.contains("[[") || color && (line.contains("(ref:") || line.contains("<<")) {
            return unsupported(offset, "link or target in a block");
        }
        // A fence inside a Markdown block is highlighted by the reference
        // as it renders, even in the viewer (not on the worker); not
        // covered. Any block with a fence line is refused.
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            return unsupported(offset, "fence inside a block");
        }
        if self.row_limit_reached() {
            return Ok(());
        }
        // Org's comma quoting: `,* x` shows as `* x`.
        let lead = line.len() - line.trim_start().len();
        let rest = &line[lead..];
        let after = rest.trim_start_matches(',');
        let (head, tail) =
            if rest.starts_with(',') && (after.starts_with('*') || after.starts_with("#+")) {
                (&line[..lead], &rest[1..])
            } else {
                (line, "")
            };
        if MAPPED && self.paragraph.joined.enabled() {
            self.block_content_with::<true>(
                ctx,
                offset,
                line,
                (head, tail),
                indent,
                block_width,
                line_no,
            )
        } else {
            self.block_content_with::<false>(
                ctx,
                offset,
                line,
                (head, tail),
                indent,
                block_width,
                line_no,
            )
        }
    }

    #[allow(clippy::too_many_arguments)] // Existing source, frame geometry and classified literal pieces.
    fn block_content_with<const RECIPES: bool>(
        &mut self,
        ctx: &Ctx<'_>,
        offset: usize,
        line: &str,
        (head, tail): (&str, &str),
        indent: usize,
        block_width: usize,
        line_no: usize,
    ) -> Result<()> {
        let color = ctx.color;
        let lead = line.len() - line.trim_start().len();
        if RECIPES {
            if tail.is_empty() {
                self.paragraph.joined.admit_fragment_at(
                    line,
                    &[super::provenance::Run {
                        kind: super::provenance::Kind::Copied,
                        rendered: 0..line.len(),
                        source: offset..offset + line.len(),
                    }],
                    line,
                    offset,
                    0,
                );
            } else {
                self.line.clear();
                self.line_provenance.clear();
                super::provenance::copy_if::<true>(
                    &mut self.line,
                    &mut self.line_provenance,
                    head,
                    offset,
                );
                super::provenance::hidden_if::<true>(
                    &mut self.line_provenance,
                    self.line.len(),
                    offset + lead..offset + lead + 1,
                );
                super::provenance::copy_if::<true>(
                    &mut self.line,
                    &mut self.line_provenance,
                    tail,
                    offset + lead + 1,
                );
                self.paragraph.joined.admit_fragment_at(
                    &self.line,
                    &self.line_provenance,
                    line,
                    offset,
                    0,
                );
            }
            self.paragraph.rows.fragment_provenance.clear();
        }
        let mut checkpoint = self.paragraph.layout.checkpoint();
        let mut converted = 0;
        let capacity = block_width.saturating_sub(4).max(1);
        let mut row_start = self.text.len();
        let mut first_run = self.provenance.len();
        self.start_block_row(indent, color);
        if line.is_empty() {
            super::provenance::blank_if::<MAPPED>(
                &mut self.provenance,
                self.text.len(),
                offset..offset,
            );
        }
        if RECIPES && line.is_empty() {
            self.paragraph
                .rows
                .fragment_provenance
                .push(super::provenance::Run {
                    kind: super::provenance::Kind::Copied,
                    rendered: self.text.len()..self.text.len(),
                    source: 0..0,
                });
        }
        let mut columns = 0;
        let mut rows = 1;
        for (part, piece) in [head, tail].into_iter().enumerate() {
            if part == 1 && !tail.is_empty() {
                super::provenance::hidden_if::<MAPPED>(
                    &mut self.provenance,
                    self.text.len(),
                    offset + lead..offset + lead + 1,
                );
                if RECIPES {
                    // The direct producer emits deletion before checking the
                    // first tail glyph's wrap. Capture it at that exact row.
                    self.paragraph.joined.capture_edges(
                        &self.paragraph.rows.fragment_provenance,
                        &mut self.paragraph.layout,
                        super::conversion::HiddenEdges::NEITHER,
                    );
                    self.paragraph.rows.fragment_provenance.clear();
                    self.paragraph.joined.capture_edges(
                        &[super::provenance::Run {
                            kind: super::provenance::Kind::Copied,
                            rendered: self.text.len()..self.text.len(),
                            source: converted..converted,
                        }],
                        &mut self.paragraph.layout,
                        super::conversion::HiddenEdges::BOTH,
                    );
                }
            }
            let mut rest = piece;
            while !rest.is_empty() {
                let glyph = &rest[..super::glyph_len(rest)];
                rest = &rest[glyph.len()..];
                let ch = glyph.chars().next().unwrap_or(' ');
                let spaces = if ch == '\t' { 4 - columns % 4 } else { 0 };
                for _ in 0..spaces.max(1) {
                    let shown = if spaces > 0 { " " } else { glyph };
                    let width = if shown.len() == ch.len_utf8() {
                        shown
                            .chars()
                            .next()
                            .and_then(UnicodeWidthChar::width)
                            .unwrap_or(0)
                    } else {
                        UnicodeWidthStr::width(shown)
                    };
                    if columns + width > capacity && columns > 0 {
                        self.end_block_row(columns, block_width, color);
                        self.publish_block_row::<RECIPES>(
                            ctx.source, row_start, first_run, checkpoint,
                        );
                        if self
                            .remaining_rows()
                            .is_some_and(|remaining| rows >= remaining)
                        {
                            if RECIPES {
                                self.paragraph.joined.clear();
                            }
                            self.push_rows(line_no, rows);
                            return Ok(());
                        }
                        checkpoint = self.paragraph.layout.checkpoint();
                        row_start = self.text.len();
                        first_run = self.provenance.len();
                        rows += 1;
                        self.start_block_row(indent, color);
                        // The source space that caused this break already
                        // separates the sigil from the next word.
                        let source_space = super::source_space_supplies_wrap_separator(ch, spaces);
                        if color {
                            super::provenance::appearance_if::<MAPPED>(
                                &mut self.text,
                                &mut self.provenance,
                                faces::LINE_WRAP_CONTINUATION.ansi,
                            );
                            super::provenance::decoration_if::<MAPPED>(
                                &mut self.text,
                                &mut self.provenance,
                                "↪",
                            );
                            super::provenance::appearance_if::<MAPPED>(
                                &mut self.text,
                                &mut self.provenance,
                                "\x1b[39m",
                            );
                            if !source_space {
                                super::provenance::decoration_if::<MAPPED>(
                                    &mut self.text,
                                    &mut self.provenance,
                                    " ",
                                );
                            }
                        } else {
                            super::provenance::decoration_if::<MAPPED>(
                                &mut self.text,
                                &mut self.provenance,
                                "↪",
                            );
                            if !source_space {
                                super::provenance::decoration_if::<MAPPED>(
                                    &mut self.text,
                                    &mut self.provenance,
                                    " ",
                                );
                            }
                        }
                        columns = 1 + usize::from(!source_space);
                    }
                    let proof_start = self.provenance.len();
                    let glyph_start = self.text.len();
                    let source = offset + glyph.as_ptr() as usize - line.as_ptr() as usize;
                    if spaces > 0 {
                        super::provenance::replacement_if::<MAPPED>(
                            &mut self.text,
                            &mut self.provenance,
                            shown,
                            source..source + 1,
                        );
                    } else {
                        super::provenance::copy_if::<MAPPED>(
                            &mut self.text,
                            &mut self.provenance,
                            shown,
                            source,
                        );
                    }
                    if RECIPES {
                        super::conversion::push_emission_slice(
                            &mut self.paragraph.rows.fragment_provenance,
                            super::provenance::Run {
                                kind: if spaces > 0 {
                                    super::provenance::Kind::Replacement
                                } else {
                                    super::provenance::Kind::Copied
                                },
                                rendered: glyph_start..self.text.len(),
                                source: converted..converted + glyph.len(),
                            },
                            &self.provenance[proof_start..],
                        );
                    }
                    columns += width;
                }
                converted += glyph.len();
            }
        }
        self.end_block_row(columns, block_width, color);
        self.publish_block_row::<RECIPES>(ctx.source, row_start, first_run, checkpoint);
        if RECIPES {
            self.paragraph.joined.clear();
        }
        self.push_rows(line_no, rows);
        Ok(())
    }

    fn publish_block_row<const RECIPES: bool>(
        &mut self,
        source: &str,
        row_start: usize,
        first_run: usize,
        checkpoint: super::conversion::Checkpoint,
    ) {
        if RECIPES {
            self.paragraph.joined.capture_edges(
                &self.paragraph.rows.fragment_provenance,
                &mut self.paragraph.layout,
                super::conversion::HiddenEdges::NEITHER,
            );
            self.paragraph.rows.fragment_provenance.clear();
            self.paragraph.layout.publish_row::<KEEP_CLASSIFIED>(
                &self.text,
                &mut self.provenance,
                row_start..self.text.len(),
                first_run,
                checkpoint,
                source,
            );
        } else {
            super::conversion::Conversion::publish_row::<KEEP_CLASSIFIED>(
                &self.text,
                &mut self.provenance,
                row_start..self.text.len(),
                first_run,
                source,
                0,
            );
        }
    }

    fn start_block_row(&mut self, indent: usize, color: bool) {
        super::provenance::decoration_spaces_if::<MAPPED>(
            &mut self.text,
            &mut self.provenance,
            indent,
        );
        if color {
            super::provenance::appearance_if::<MAPPED>(
                &mut self.text,
                &mut self.provenance,
                FRAME_BG.ansi,
            );
            super::provenance::appearance_if::<MAPPED>(
                &mut self.text,
                &mut self.provenance,
                FRAME_COLOR.ansi,
            );
            super::provenance::decoration_if::<MAPPED>(&mut self.text, &mut self.provenance, "│");
            super::provenance::appearance_if::<MAPPED>(
                &mut self.text,
                &mut self.provenance,
                "\x1b[0m",
            );
            super::provenance::appearance_if::<MAPPED>(
                &mut self.text,
                &mut self.provenance,
                FRAME_BG.ansi,
            );
            super::provenance::decoration_if::<MAPPED>(&mut self.text, &mut self.provenance, " ");
        } else {
            super::provenance::decoration_if::<MAPPED>(&mut self.text, &mut self.provenance, "│ ");
        }
    }

    fn end_block_row(&mut self, columns: usize, block_width: usize, color: bool) {
        let padding = block_width.saturating_sub(columns + 3);
        if color {
            super::provenance::appearance_if::<MAPPED>(
                &mut self.text,
                &mut self.provenance,
                "\x1b[0m",
            );
            super::provenance::appearance_if::<MAPPED>(
                &mut self.text,
                &mut self.provenance,
                FRAME_BG.ansi,
            );
            super::provenance::decoration_spaces_if::<MAPPED>(
                &mut self.text,
                &mut self.provenance,
                padding,
            );
            super::provenance::appearance_if::<MAPPED>(
                &mut self.text,
                &mut self.provenance,
                FRAME_COLOR.ansi,
            );
            super::provenance::decoration_if::<MAPPED>(&mut self.text, &mut self.provenance, "│");
            super::provenance::appearance_if::<MAPPED>(
                &mut self.text,
                &mut self.provenance,
                "\x1b[0m",
            );
        } else {
            super::provenance::decoration_spaces_if::<MAPPED>(
                &mut self.text,
                &mut self.provenance,
                padding,
            );
            super::provenance::decoration_if::<MAPPED>(&mut self.text, &mut self.provenance, "│");
        }
        super::provenance::decoration_if::<MAPPED>(&mut self.text, &mut self.provenance, "\n");
    }
}

/// A cell that fits its column, written as its one row: as [`wrap_cell`]
/// writes a row (each run of one style opened once and closed with a
/// reset), in one pass over the cell's text, without glyph records or a
/// style table. A cell that starts with a blank, which `wrap_cell` drops,
/// is left to it: returns false having written nothing.
fn copy_cell<const MAPPED: bool>(
    table: &mut TableArena,
    from: usize,
    to: usize,
    column: usize,
) -> bool {
    let TableArena {
        cells,
        style,
        active,
        visual,
        visual_provenance,
        visual_rows,
        ..
    } = table;
    let content = &cells[from..to];
    style.clear();
    active.clear();
    let written = visual.len();
    let mut at = 0;
    while at < content.len() {
        let rest = &content[at..];
        if let Some(after) = rest.strip_prefix("\x1b[") {
            if let Some(end) = after.find('m') {
                let escape = &rest[..end + 3];
                if escape == "\x1b[0m" {
                    style.clear();
                } else {
                    style.push_str(escape);
                }
                at += end + 3;
                continue;
            }
        }
        // The text up to the next escape shares one style.
        let run = memchr::memchr(0x1b, &rest.as_bytes()[1..]).map_or(rest.len(), |next| next + 1);
        let text = &rest[..run];
        if written == visual.len() && active.is_empty() && text.starts_with(char::is_whitespace) {
            return false;
        }
        if *active != *style {
            if !active.is_empty() {
                super::provenance::appearance_if::<MAPPED>(visual, visual_provenance, "\x1b[0m");
            }
            super::provenance::appearance_if::<MAPPED>(visual, visual_provenance, style);
            active.clone_from(style);
        }
        super::provenance::copy_if::<MAPPED>(visual, visual_provenance, text, from + at);
        at += run;
    }
    if !active.is_empty() {
        super::provenance::appearance_if::<MAPPED>(visual, visual_provenance, "\x1b[0m");
    }
    let shown = visible_width(&visual[written..]);
    visual_rows.push((column, written, visual.len(), shown));
    true
}

/// `wrap_table_cell` over `table.cells[from..to]` into `table.visual`: the
/// cell's glyphs, each with the style it is drawn in, broken into rows of
/// `width` columns at spaces. Returns the number of rows.
fn wrap_cell<const MAPPED: bool>(
    table: &mut TableArena,
    from: usize,
    to: usize,
    width: usize,
    column: usize,
    row_limit: Option<usize>,
) -> usize {
    let TableArena {
        cells,
        glyphs,
        current,
        carry,
        wrapped,
        row_bounds,
        styles,
        style_ranges,
        style,
        visual,
        visual_provenance,
        visual_rows,
        ..
    } = table;
    let content = &cells[from..to];
    glyphs.clear();
    styles.clear();
    style_ranges.clear();
    style_ranges.push((0, 0));
    style.clear();
    // The style of the last glyph, and whether an escape has changed the
    // style since: the next glyph takes the last one's index when its style
    // reads the same, index 0 when it has none, else a new one. Rows only
    // compare a glyph's style with its neighbour's and with none, so no
    // search of the earlier styles is needed.
    let mut style_index = 0;
    let mut changed = false;
    let mut previous_char = '\0';
    let mut previous_end = usize::MAX;
    let mut at = 0;
    while at < content.len() {
        let rest = &content[at..];
        if let Some(after) = rest.strip_prefix("\x1b[") {
            if let Some(end) = after.find('m') {
                let escape = &rest[..end + 3];
                if escape == "\x1b[0m" {
                    style.clear();
                } else {
                    style.push_str(escape);
                }
                at += end + 3;
                changed = true;
                continue;
            }
        }
        if std::mem::take(&mut changed) {
            let (start, stop) = style_ranges[style_index];
            if styles[start..stop] != **style {
                style_index = if style.is_empty() {
                    0
                } else {
                    let start = styles.len();
                    styles.push_str(style);
                    style_ranges.push((start, styles.len()));
                    style_ranges.len() - 1
                };
            }
        }
        let ch = rest.chars().next().unwrap_or(' ');
        let end = at + ch.len_utf8();
        if super::continues_glyph(previous_char, ch) && previous_end == at && !glyphs.is_empty() {
            let last = glyphs.len() - 1;
            glyphs[last].1 = end;
            glyphs[last].3 = UnicodeWidthStr::width(&content[glyphs[last].0..end]);
        } else {
            glyphs.push((
                at,
                end,
                style_index,
                UnicodeWidthChar::width(ch).unwrap_or(0),
            ));
        }
        previous_char = ch;
        previous_end = end;
        at = end;
    }
    let is_space =
        |glyph: &(usize, usize, usize, usize)| content[glyph.0..].starts_with(char::is_whitespace);
    current.clear();
    wrapped.clear();
    row_bounds.clear();
    fn push_row(
        wrapped: &mut Vec<(usize, usize, usize, usize)>,
        row_bounds: &mut Vec<(usize, usize)>,
        current: &mut Vec<(usize, usize, usize, usize)>,
    ) {
        let start = wrapped.len();
        wrapped.extend_from_slice(current);
        row_bounds.push((start, wrapped.len()));
        current.clear();
    }
    let mut columns = 0;
    for &glyph in glyphs.iter() {
        let char_width = glyph.3;
        if columns + char_width > width && !current.is_empty() {
            match current.iter().rposition(is_space) {
                Some(split) if split > 0 => {
                    carry.clear();
                    carry.extend_from_slice(&current[split + 1..]);
                    current.truncate(split);
                    push_row(wrapped, row_bounds, current);
                    let leading = carry.iter().take_while(|glyph| is_space(glyph)).count();
                    current.extend_from_slice(&carry[leading..]);
                    columns = current.iter().map(|glyph| glyph.3).sum();
                }
                _ => {
                    push_row(wrapped, row_bounds, current);
                    columns = 0;
                }
            }
            if row_limit.is_some_and(|limit| row_bounds.len() >= limit) {
                break;
            }
            if columns + char_width > width && !current.is_empty() {
                push_row(wrapped, row_bounds, current);
                columns = 0;
            }
            if row_limit.is_some_and(|limit| row_bounds.len() >= limit) {
                break;
            }
        }
        if current.is_empty() && is_space(&glyph) {
            continue;
        }
        columns += char_width;
        current.push(glyph);
    }
    if (!current.is_empty() || row_bounds.is_empty())
        && row_limit.is_none_or(|limit| row_bounds.len() < limit)
    {
        push_row(wrapped, row_bounds, current);
    }
    let link = faces::LINK.ansi;
    let style_of = |index: usize| {
        let (start, stop) = style_ranges[index];
        &styles[start..stop]
    };
    let mut previous_ended_link = false;
    for &(start, stop) in row_bounds.iter() {
        let row = &wrapped[start..stop];
        let continues_link = previous_ended_link
            && row
                .first()
                .is_some_and(|glyph| style_of(glyph.2).contains(link));
        previous_ended_link = row
            .last()
            .is_some_and(|glyph| style_of(glyph.2).contains(link));
        let written = visual.len();
        let mut active = 0;
        for (index, glyph) in row.iter().enumerate() {
            if glyph.2 != active {
                if active != 0 {
                    super::provenance::appearance_if::<MAPPED>(
                        visual,
                        visual_provenance,
                        "\x1b[0m",
                    );
                }
                let style = style_of(glyph.2);
                match style.find(link).filter(|_| index == 0 && continues_link) {
                    Some(at) => {
                        super::provenance::appearance_if::<MAPPED>(
                            visual,
                            visual_provenance,
                            &style[..at],
                        );
                        super::provenance::appearance_if::<MAPPED>(
                            visual,
                            visual_provenance,
                            faces::link_continuation(),
                        );
                        super::provenance::appearance_if::<MAPPED>(
                            visual,
                            visual_provenance,
                            &style[at + link.len()..],
                        );
                    }
                    None => {
                        super::provenance::appearance_if::<MAPPED>(visual, visual_provenance, style)
                    }
                }
                active = glyph.2;
            }
            super::provenance::copy_if::<MAPPED>(
                visual,
                visual_provenance,
                &content[glyph.0..glyph.1],
                from + glyph.0,
            );
        }
        if active != 0 {
            super::provenance::appearance_if::<MAPPED>(visual, visual_provenance, "\x1b[0m");
        }
        let shown = visible_width(&visual[written..]);
        visual_rows.push((column, written, visual.len(), shown));
    }
    row_bounds.len()
}

/// orgize's description list tag of an unordered item line: the end of
/// the tag (before its `::`) and the start of the item's text after it.
/// orgize takes the first colon of the line, when a second follows it.
fn item_tag(line: &str) -> Option<(usize, usize)> {
    let bytes = line.as_bytes();
    let mut at = indent_of(line);
    if !matches!(bytes.get(at), Some(b'-' | b'+' | b'*')) {
        return None;
    }
    at += 1;
    while matches!(bytes.get(at), Some(b' ' | b'\t')) {
        at += 1;
    }
    if bytes.get(at) == Some(&b'[')
        && matches!(bytes.get(at + 1), Some(b' ' | b'X' | b'-'))
        && bytes.get(at + 2) == Some(&b']')
    {
        at += 3;
        while matches!(bytes.get(at), Some(b' ' | b'\t')) {
            at += 1;
        }
    }
    let colon = at + line[at..].find(':')?;
    if colon == at || bytes.get(colon + 1) != Some(&b':') {
        return None;
    }
    let mut content = colon + 2;
    while matches!(bytes.get(content), Some(b' ' | b'\t')) {
        content += 1;
    }
    Some((colon, content))
}

fn push_spaces(out: &mut String, count: usize) {
    out.extend(std::iter::repeat_n(' ', count));
}

#[cfg(test)]
mod tests;
