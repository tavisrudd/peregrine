//! Read-only terminal preview and interactive explorer for Org documents.

#[cfg(test)]
mod alloc_count;
mod document;
mod input_safety;
mod latex;
mod source_outline;
mod tui;

use clap::Parser;
use document::ViewKind;
use orgize::{
    ast::{Clock, Drawer, Headline, Keyword, PropertyDrawer},
    rowan::ast::AstNode,
    ParseConfig, SyntaxKind,
};
use std::borrow::Cow;
use std::ffi::OsString;
use std::io::{self, IsTerminal, Write};
use std::os::unix::ffi::OsStringExt;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc, Arc, Once, OnceLock,
};
use std::{
    collections::{HashMap, HashSet},
    env, fs,
    hash::{BuildHasherDefault, DefaultHasher},
    path::{Path, PathBuf},
    process::{self, Command},
    thread,
    time::Instant,
};
use syntect::{
    easy::HighlightLines,
    highlighting::{Color, ThemeSet},
    parsing::SyntaxSet,
};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

type Range = (usize, usize);
type InlineSpan = (usize, usize, SyntaxKind);

/// A `HashMap` with fixed SipHash keys instead of per-process random ones.
/// Probe sequences, and so instruction counts, then repeat exactly from run
/// to run, which the instruction-count comparisons in `performance.org`
/// rely on. The maps hold labels from the document being viewed, so there is
/// no untrusted remote input to defend against collision flooding.
pub(crate) type StableHashMap<K, V> = HashMap<K, V, BuildHasherDefault<DefaultHasher>>;

/// Structure of an Org document as parsed by orgize, in source byte offsets.
/// The renderer, outline and link scanners read these instead of rescanning
/// the raw text, so they agree on what is a heading, block or math.
#[derive(Default)]
struct OrgStructure {
    /// Merged ranges that are not drawn: meta and folded subtrees, drawers,
    /// clocks and keywords.
    excluded: Vec<Range>,
    headings: HeadingArena,
    /// Single-line inline objects, sorted by start then by descending end.
    inline: Vec<InlineSpan>,
    drawers: Vec<DrawerRange>,
    latex_environments: Vec<Range>,
    /// Blocks drawn as a box, from `#+begin_` to `#+end_`, that are not
    /// inside another such block. A `#+begin_` line without its end line
    /// before the next heading is not a block, as in Org.
    blocks: Vec<BlockRange>,
    /// `#+begin_center` blocks, whose contents render as centered text.
    centers: Vec<BlockRange>,
    /// LaTeX fragments that span lines, such as `\[ ... \]` over several
    /// lines. Bounded by their paragraph, so a stray delimiter cannot run on.
    display_math: Vec<Range>,
}
const ORG_LATEX_COLOR: &str = "\x1b[38;2;188;143;203m";

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum TodoKeyword {
    None,
    Todo,
    Started,
    Waiting,
    Done,
    Cancelled,
    /// A keyword from the file's own `#+TODO:` line, not yet done.
    OtherTodo,
    /// A done keyword from the file's own `#+TODO:` line.
    OtherDone,
}

impl TodoKeyword {
    fn from_str(value: Option<&str>, done: bool) -> Self {
        match value {
            Some("TODO") => Self::Todo,
            Some("STARTED") => Self::Started,
            Some("WAITING") => Self::Waiting,
            Some("DONE") => Self::Done,
            Some("CANCELLED") => Self::Cancelled,
            Some(_) if done => Self::OtherDone,
            Some(_) => Self::OtherTodo,
            None => Self::None,
        }
    }

    /// The built-in keyword's text; `None` for no keyword or a file's own.
    fn as_str(self) -> Option<&'static str> {
        match self {
            Self::None | Self::OtherTodo | Self::OtherDone => None,
            Self::Todo => Some("TODO"),
            Self::Started => Some("STARTED"),
            Self::Waiting => Some("WAITING"),
            Self::Done => Some("DONE"),
            Self::Cancelled => Some("CANCELLED"),
        }
    }

    /// The built-in keyword whose face a file's own keyword borrows.
    fn face(self) -> Option<&'static str> {
        match self {
            Self::OtherTodo => Some("TODO"),
            Self::OtherDone => Some("DONE"),
            other => other.as_str(),
        }
    }
}

/// TODO keywords for the parser: the built-in set plus any declared on the
/// file's `#+TODO:`, `#+SEQ_TODO:` or `#+TYP_TODO:` lines (`A B | C`).
fn todo_keywords(source: &str) -> (Vec<String>, Vec<String>) {
    let mut todo: Vec<String> = ["TODO", "STARTED", "WAITING"].map(String::from).into();
    let mut done: Vec<String> = ["DONE", "CANCELLED"].map(String::from).into();
    let bytes = source.as_bytes();
    // A char pattern searches with memchr; only `#+` at a line start counts.
    for (at, _) in source.match_indices('#') {
        if (at > 0 && bytes[at - 1] != b'\n') || bytes.get(at + 1) != Some(&b'+') {
            continue;
        }
        let line = source[at..].lines().next().unwrap_or("");
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        if !["#+todo", "#+seq_todo", "#+typ_todo"]
            .iter()
            .any(|name| key.eq_ignore_ascii_case(name))
        {
            continue;
        }
        let (active, finished) = value.split_once('|').unwrap_or((value, ""));
        let mut active: Vec<_> = active.split_whitespace().collect();
        let mut finished: Vec<_> = finished.split_whitespace().collect();
        if finished.is_empty() {
            // Without a bar the last keyword is the done state.
            finished.extend(active.pop());
        }
        for (list, words) in [(&mut todo, active), (&mut done, finished)] {
            for word in words {
                // Drop fast-access keys such as `NEXT(n)`.
                let word = word.split('(').next().unwrap_or(word);
                if !word.is_empty() && !list.iter().any(|known| known == word) {
                    list.push(word.to_owned());
                }
            }
        }
    }
    (todo, done)
}

#[repr(C)]
struct HeadingMeta {
    offset: usize,
    level: usize,
    title_offset: usize,
    title_len: usize,
    title_start: usize,
    /// Bytes of `:tags:` stored in the arena right after the title.
    tags_len: usize,
    keyword: TodoKeyword,
    /// Priority cookie letter, such as `b'A'` for `[#A]`; 0 for none.
    priority: u8,
    folded: bool,
}

const _: () = assert!(std::mem::size_of::<HeadingMeta>() == 7 * std::mem::size_of::<usize>());

#[derive(Default)]
struct HeadingArena {
    items: Vec<HeadingMeta>,
    titles: String,
}

impl HeadingArena {
    fn title(&self, item: &HeadingMeta) -> &str {
        &self.titles[item.title_offset..item.title_offset + item.title_len]
    }

    fn tags(&self, item: &HeadingMeta) -> &str {
        let start = item.title_offset + item.title_len;
        &self.titles[start..start + item.tags_len]
    }

    /// The heading's TODO keyword as written, including a file's own.
    fn keyword<'a>(&self, item: &HeadingMeta, source: &'a str) -> Option<&'a str> {
        if item.keyword == TodoKeyword::None {
            return None;
        }
        source
            .get(item.offset + item.level..)?
            .split_whitespace()
            .next()
    }

    fn before(&self, offset: usize) -> Option<&HeadingMeta> {
        let end = self
            .items
            .partition_point(|heading| heading.offset <= offset);
        end.checked_sub(1).map(|index| &self.items[index])
    }
}

/// Line boundaries of an Org block, from orgize's block node.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct BlockRange {
    /// Start of the `#+begin_` line.
    begin: usize,
    /// Start of the `#+end_` line.
    end_line: usize,
    /// End of the `#+end_` line, including its newline.
    end: usize,
    kind: SyntaxKind,
}

fn is_block_kind(kind: SyntaxKind) -> bool {
    matches!(
        kind,
        SyntaxKind::SOURCE_BLOCK
            | SyntaxKind::EXAMPLE_BLOCK
            | SyntaxKind::EXPORT_BLOCK
            | SyntaxKind::COMMENT_BLOCK
            | SyntaxKind::QUOTE_BLOCK
            | SyntaxKind::VERSE_BLOCK
            | SyntaxKind::SPECIAL_BLOCK
            | SyntaxKind::CENTER_BLOCK
    )
}

/// Advance `cursor` past blocks that end at or before `offset` and return
/// the block containing `offset`, if any. Blocks must be sorted and disjoint.
fn block_at(blocks: &[BlockRange], cursor: &mut usize, offset: usize) -> Option<BlockRange> {
    while blocks.get(*cursor).is_some_and(|block| block.end <= offset) {
        *cursor += 1;
    }
    blocks
        .get(*cursor)
        .copied()
        .filter(|block| block.begin <= offset)
}

#[derive(Clone, Copy)]
struct DrawerRange {
    start: usize,
    end: usize,
    properties: bool,
    logbook: bool,
}

#[derive(Clone, Debug)]
struct HeadingRow {
    row: usize,
    offset: usize,
    level: usize,
    title: String,
}

struct RenderOutput {
    text: String,
    headings: Vec<HeadingRow>,
    source_first_lines: Vec<Option<usize>>,
    source_lines: Vec<Option<usize>>,
    code_blocks: Vec<CodeBlockSpan>,
}

impl RenderOutput {
    fn row_contains_line(&self, row: usize, line: usize) -> bool {
        self.source_first_lines
            .get(row)
            .copied()
            .flatten()
            .zip(self.source_lines.get(row).copied().flatten())
            .is_some_and(|(first, last)| first <= line && line <= last)
    }

    fn row_for_line(&self, line: usize) -> Option<usize> {
        (0..self.source_lines.len()).find(|row| self.row_contains_line(*row, line))
    }
}

#[derive(Clone, Copy)]
struct ParagraphLayout {
    fill_column: usize,
    markdown: bool,
}

impl ParagraphLayout {
    fn for_path(path: &Path) -> Self {
        let columns = FILL_COLUMNS.get().copied().unwrap_or_default();
        let kind = ViewKind::of(path);
        Self {
            fill_column: match kind {
                ViewKind::Markdown => columns.markdown,
                _ => columns.org,
            },
            markdown: kind == ViewKind::Markdown,
        }
    }

    fn width(self, available: usize) -> usize {
        self.fill_column.min(available)
    }
}

#[derive(Clone, Copy)]
struct FillColumns {
    org: usize,
    markdown: usize,
}

impl Default for FillColumns {
    fn default() -> Self {
        Self {
            org: 80,
            markdown: 80,
        }
    }
}

static FILL_COLUMNS: OnceLock<FillColumns> = OnceLock::new();

#[derive(Clone, Copy)]
#[repr(C)]
struct CodeBlockSpan {
    start_row: usize,
    end_row: usize,
    start_byte: usize,
    end_byte: usize,
    indent: usize,
}

const _: () = assert!(std::mem::size_of::<CodeBlockSpan>() == 5 * std::mem::size_of::<usize>());

// Match doom-vibrant's outline palette, including the local outline-2 override.
fn heading_style(level: usize, done: bool) -> &'static str {
    if done {
        return "\x1b[38;2;153;153;153m"; // org-headline-done: gray60
    }
    match level {
        1 => "\x1b[1;38;2;81;175;239m",  // blue
        2 => "\x1b[38;2;197;123;219m",   // local outline-2: #C57BDB, normal
        3 => "\x1b[1;38;2;169;145;241m", // violet
        4 => "\x1b[1;38;2;124;195;243m", // blue lightened 25%
        5 => "\x1b[1;38;2;211;156;228m", // magenta lightened 25%
        6 => "\x1b[1;38;2;168;215;247m", // blue lightened 50%
        7 => "\x1b[1;38;2;226;189;237m", // magenta lightened 50%
        _ => "\x1b[1;38;2;220;239;251m", // blue lightened 80%
    }
}

fn todo_style(keyword: &str) -> &'static str {
    match keyword {
        "TODO" => "\x1b[1;38;2;0;95;255m",
        "DONE" | "CANCELLED" => "\x1b[1;38;2;34;139;34m",
        "STARTED" | "WAITING" => "\x1b[1;38;2;255;165;0m",
        _ => "",
    }
}

const ORG_COMMENT_COLOR: &str = "\x1b[38;2;96;101;111m";
const ORG_PRIORITY_COLOR: &str = "\x1b[38;2;255;165;0m";
const ORG_TAG_COLOR: &str = "\x1b[38;2;98;104;110m";

fn heading_bullet(level: usize, keyword: Option<&str>) -> &'static str {
    match keyword {
        Some("TODO") => "⌖",
        Some("DONE") => "✔",
        _ => match level {
            1 => "◉",
            2 => "◈", // terminal fallback for the composed ⬖ bullet
            3 => "○",
            _ => "▷",
        },
    }
}

fn visible_source(source: &str, folded: &HashSet<usize>, show_drawers: bool) -> OrgStructure {
    let config = ParseConfig {
        todo_keywords: todo_keywords(source),
        ..Default::default()
    };
    let org = config.parse(source);
    let mut excluded = Vec::new();
    let mut headings = HeadingArena::default();
    let mut inline = Vec::new();
    let mut drawers = Vec::new();
    let mut latex_environments = Vec::new();
    let mut display_math = Vec::new();
    let mut blocks = Vec::new();
    let mut centers = Vec::new();
    for node in org.document().syntax().descendants() {
        if is_block_kind(node.kind())
            && !node.ancestors().skip(1).any(|ancestor| {
                is_block_kind(ancestor.kind()) && ancestor.kind() != SyntaxKind::CENTER_BLOCK
            })
        {
            let child = |kind| node.children().find(|child| child.kind() == kind);
            if let (Some(begin), Some(end)) =
                (child(SyntaxKind::BLOCK_BEGIN), child(SyntaxKind::BLOCK_END))
            {
                let block = BlockRange {
                    begin: begin.text_range().start().into(),
                    end_line: end.text_range().start().into(),
                    end: end.text_range().end().into(),
                    kind: node.kind(),
                };
                if node.kind() == SyntaxKind::CENTER_BLOCK {
                    centers.push(block);
                } else {
                    blocks.push(block);
                }
            }
        }
        if let Some(headline) = Headline::cast(node.clone()) {
            let start: usize = headline.syntax().text_range().start().into();
            let end: usize = headline.syntax().text_range().end().into();
            // One pass over the headline's own children, reading text as
            // source slices; the section and child headlines come after.
            let mut title = "";
            let mut title_start = start;
            let mut keyword = TodoKeyword::None;
            let mut priority = 0;
            let mut tags = "";
            for child in headline.syntax().children_with_tokens() {
                let range = child.text_range();
                let text = &source[usize::from(range.start())..usize::from(range.end())];
                match child.kind() {
                    SyntaxKind::HEADLINE_KEYWORD_TODO | SyntaxKind::HEADLINE_KEYWORD_DONE => {
                        keyword = TodoKeyword::from_str(
                            Some(text),
                            child.kind() == SyntaxKind::HEADLINE_KEYWORD_DONE,
                        );
                    }
                    SyntaxKind::HEADLINE_PRIORITY => {
                        priority = text
                            .trim()
                            .strip_prefix("[#")
                            .and_then(|rest| rest.bytes().next())
                            .unwrap_or(0);
                    }
                    SyntaxKind::HEADLINE_TITLE => {
                        title = text.trim();
                        title_start =
                            usize::from(range.start()) + (text.len() - text.trim_start().len());
                    }
                    SyntaxKind::HEADLINE_TAGS => tags = text.trim(),
                    SyntaxKind::SECTION | SyntaxKind::HEADLINE => break,
                    _ => {}
                }
            }
            let is_comment = title == "COMMENT" || title.starts_with("COMMENT ");
            if (headline.level() == 1 && title == "meta") || (is_comment && !show_drawers) {
                excluded.push((start, end));
            } else {
                let is_folded = folded.contains(&start);
                if is_folded {
                    let body_start = source[start..end].find('\n').map_or(end, |n| start + n + 1);
                    excluded.push((body_start, end));
                }
                let title_offset = headings.titles.len();
                headings.titles.push_str(title);
                headings.titles.push_str(tags);
                headings.items.push(HeadingMeta {
                    offset: start,
                    level: headline.level(),
                    title_offset,
                    title_len: title.len(),
                    title_start,
                    tags_len: tags.len(),
                    keyword,
                    priority,
                    folded: is_folded,
                });
            }
        }
        if PropertyDrawer::can_cast(node.kind()) || Drawer::can_cast(node.kind()) {
            let range = node.text_range();
            let start = range.start().into();
            let end = range.end().into();
            drawers.push(DrawerRange {
                start,
                end,
                properties: PropertyDrawer::can_cast(node.kind()),
                logbook: source[start..]
                    .lines()
                    .next()
                    .is_some_and(|line| line.trim().eq_ignore_ascii_case(":LOGBOOK:")),
            });
            if !show_drawers {
                excluded.push((start, end));
            }
        }
        if !show_drawers && Clock::can_cast(node.kind()) {
            let range = node.text_range();
            excluded.push((range.start().into(), range.end().into()));
        }
        if node.kind() == SyntaxKind::LATEX_ENVIRONMENT {
            let range = node.text_range();
            latex_environments.push((range.start().into(), range.end().into()));
        }
        if Keyword::can_cast(node.kind())
            && !node
                .to_string()
                .trim_start()
                .to_ascii_lowercase()
                .starts_with("#+results:")
        {
            let range = node.text_range();
            excluded.push((range.start().into(), range.end().into()));
        }
        if matches!(
            node.kind(),
            SyntaxKind::CODE
                | SyntaxKind::VERBATIM
                | SyntaxKind::BOLD
                | SyntaxKind::ITALIC
                | SyntaxKind::UNDERLINE
                | SyntaxKind::STRIKE
                | SyntaxKind::LINK
                | SyntaxKind::TARGET
                | SyntaxKind::RADIO_TARGET
                | SyntaxKind::TIMESTAMP_ACTIVE
                | SyntaxKind::TIMESTAMP_INACTIVE
                | SyntaxKind::LATEX_FRAGMENT
        ) {
            let range = node.text_range();
            let (start, end): (usize, usize) = (range.start().into(), range.end().into());
            if !source[start..end].contains('\n') {
                inline.push((start, end, node.kind()));
            } else if node.kind() == SyntaxKind::LATEX_FRAGMENT {
                display_math.push((start, end));
            }
        }
    }
    excluded.sort_unstable();
    let mut kept = 0;
    for index in 0..excluded.len() {
        let (start, end) = excluded[index];
        if kept > 0 && start <= excluded[kept - 1].1 {
            excluded[kept - 1].1 = excluded[kept - 1].1.max(end);
        } else {
            excluded[kept] = (start, end);
            kept += 1;
        }
    }
    excluded.truncate(kept);
    headings
        .items
        .sort_unstable_by_key(|heading| heading.offset);
    inline.sort_unstable_by_key(|(start, end, _)| (*start, usize::MAX - *end));
    drawers.sort_unstable_by_key(|drawer| drawer.start);
    latex_environments.sort_unstable_by_key(|range| range.0);
    display_math.sort_unstable();
    blocks.sort_unstable_by_key(|block| block.begin);
    centers.sort_unstable_by_key(|block| block.begin);
    OrgStructure {
        excluded,
        blocks,
        centers,
        headings,
        inline,
        drawers,
        latex_environments,
        display_math,
    }
}

fn starts_ascii_ci(text: &str, prefix: &str) -> bool {
    text.get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

fn org_link_close(text: &str) -> Option<usize> {
    let mut close = text.find("]]")?;
    while text.as_bytes().get(close + 2) == Some(&b']') {
        close += 1;
    }
    Some(close)
}

fn custom_id_labels(source: &str, headings: &HeadingArena) -> StableHashMap<String, String> {
    let mut labels = StableHashMap::default();
    let mut offset = 0;
    for raw in source.split_inclusive('\n') {
        let line = raw.trim();
        if line
            .get(..11)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(":custom_id:"))
        {
            let id = line[11..].trim();
            if let Some(heading) = headings.before(offset).filter(|_| !id.is_empty()) {
                labels.insert(id.to_owned(), headings.title(heading).to_owned());
            }
        }
        offset += raw.len();
    }
    labels
}

fn link_label<'a>(
    target: &'a str,
    raw_label: &'a str,
    labels: &'a StableHashMap<String, String>,
) -> &'a str {
    if !raw_label.is_empty() {
        raw_label
    } else {
        target
            .strip_prefix('#')
            .and_then(|id| labels.get(id))
            .map_or(target, String::as_str)
    }
}

fn excluded_overlaps(excluded: &[Range], cursor: &mut usize, start: usize, end: usize) -> bool {
    while excluded.get(*cursor).is_some_and(|range| range.1 <= start) {
        *cursor += 1;
    }
    excluded
        .get(*cursor)
        .is_some_and(|range| range.0 < end && range.1 > start)
}

fn link_labels(
    line: &str,
    offset: usize,
    spans: &[InlineSpan],
    color: bool,
    labels: &StableHashMap<String, String>,
) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    let mut rest_offset = offset;
    while let Some(start) = rest.find("[[") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = org_link_close(after) else {
            out.push_str(&rest[start..]);
            return out;
        };
        let link = &after[..end];
        if let Some((target, raw_label)) = link.split_once("][") {
            let label = link_label(target, raw_label, labels);
            let label_offset = rest_offset + start + 4 + target.len();
            if color {
                out.push_str("\x1b[1;4;38;2;81;175;239m");
            }
            out.push_str(&inline_text(label, label_offset, spans, false, labels));
            if color {
                out.push_str("\x1b[0m");
            }
        } else {
            if color {
                out.push_str("\x1b[1;4;38;2;81;175;239m");
            }
            // A link without a description shows its target, or the heading
            // a `#custom-id` target names.
            out.push_str(link_label(link, "", labels));
            if color {
                out.push_str("\x1b[0m");
            }
        }
        rest_offset += start + 2 + end + 2;
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    out
}

fn inline_style(kind: SyntaxKind) -> &'static str {
    match kind {
        SyntaxKind::CODE => "\x1b[38;2;255;211;155m", // org-code: burlywood1
        SyntaxKind::VERBATIM => "\x1b[38;2;123;194;117m", // org-verbatim: green
        SyntaxKind::BOLD => "\x1b[1m",
        SyntaxKind::ITALIC => "\x1b[3m",
        SyntaxKind::UNDERLINE => "\x1b[4m",
        SyntaxKind::STRIKE => "\x1b[9m",
        SyntaxKind::TIMESTAMP_ACTIVE | SyntaxKind::TIMESTAMP_INACTIVE => ORG_DATE_COLOR,
        SyntaxKind::LATEX_FRAGMENT => ORG_LATEX_COLOR,
        _ => "",
    }
}

const ORG_TARGET_COLOR: &str = "\x1b[38;2;198;164;108m";
const ORG_ANCHOR_STYLE: &str = "\x1b[1;38;2;198;164;108m";
const ORG_ANCHOR_GLYPH: &str = "🏳";

fn append_anchor(out: &mut String, color: bool, parent_style: &str) {
    if color {
        out.push_str(ORG_ANCHOR_STYLE);
    }
    out.push_str(ORG_ANCHOR_GLYPH);
    if color {
        out.push_str("\x1b[0m");
        out.push_str(parent_style);
    }
}

fn inline_text(
    line: &str,
    offset: usize,
    spans: &[InlineSpan],
    color: bool,
    labels: &StableHashMap<String, String>,
) -> String {
    fn render_range(
        line: &str,
        base: usize,
        range: std::ops::Range<usize>,
        spans: &[InlineSpan],
        color: bool,
        labels: &StableHashMap<String, String>,
        parent_style: &str,
    ) -> String {
        let mut out = String::new();
        let mut cursor = range.start;
        for (span_start, span_end, kind) in spans {
            if *span_start < cursor || *span_end > range.end || *span_start < range.start {
                continue;
            }
            out.push_str(&line[cursor - base..span_start - base]);
            if *kind == SyntaxKind::LINK {
                out.push_str(&link_labels(
                    &line[span_start - base..span_end - base],
                    *span_start,
                    spans,
                    color,
                    labels,
                ));
                if color {
                    out.push_str(parent_style);
                }
            } else if matches!(kind, SyntaxKind::TARGET | SyntaxKind::RADIO_TARGET) {
                append_anchor(&mut out, color, parent_style);
            } else if matches!(
                kind,
                SyntaxKind::TIMESTAMP_ACTIVE | SyntaxKind::TIMESTAMP_INACTIVE
            ) {
                if color {
                    out.push_str(ORG_DATE_COLOR);
                }
                out.push_str(&line[span_start - base..span_end - base]);
                if color {
                    out.push_str("\x1b[0m");
                    out.push_str(parent_style);
                }
            } else if *kind == SyntaxKind::LATEX_FRAGMENT {
                if color {
                    out.push_str(ORG_LATEX_COLOR);
                }
                let fragment = &line[span_start - base..span_end - base];
                out.push_str(&latex::fragment(fragment));
                if color {
                    out.push_str("\x1b[0m");
                }
                for _ in fragment.match_indices("\\label{") {
                    append_anchor(&mut out, color, "");
                }
                if color {
                    out.push_str(parent_style);
                }
            } else if span_end - span_start >= 2 {
                let style = inline_style(*kind);
                if color {
                    out.push_str(style);
                }
                let nested_style = format!("{parent_style}{style}");
                out.push_str(&render_range(
                    line,
                    base,
                    span_start + 1..span_end - 1,
                    spans,
                    color,
                    labels,
                    &nested_style,
                ));
                if color {
                    out.push_str("\x1b[0m");
                    out.push_str(parent_style);
                }
            }
            cursor = *span_end;
        }
        out.push_str(&line[cursor - base..range.end - base]);
        out
    }
    let first = spans.partition_point(|(start, _, _)| *start < offset);
    let last = spans.partition_point(|(start, _, _)| *start < offset + line.len());
    let mut line_spans = spans[first..last].to_vec();
    let mut search_from = 0;
    while let Some(relative) = line[search_from..].find("[[") {
        let start = search_from + relative;
        let Some(relative_end) = org_link_close(&line[start + 2..]) else {
            break;
        };
        let end = start + 2 + relative_end + 2;
        if !line_spans.iter().any(|(span_start, span_end, kind)| {
            matches!(
                kind,
                SyntaxKind::CODE | SyntaxKind::VERBATIM | SyntaxKind::LATEX_FRAGMENT
            ) && *span_start < offset + end
                && *span_end > offset + start
        }) {
            line_spans.retain(|(span_start, span_end, _)| {
                *span_start >= offset + end || *span_end <= offset + start
            });
            line_spans.push((offset + start, offset + end, SyntaxKind::LINK));
        }
        search_from = end;
    }
    // orgize rejects `$x$` before punctuation, which Org accepts, so find
    // single-dollar math again with Org's border rules. `$HOME/$USER` and
    // `$5-$10` fail them: the closing `$` is followed by a letter or digit.
    let bytes = line.as_bytes();
    let mut index = 0;
    while let Some(relative) = bytes[index..].iter().position(|byte| *byte == b'$') {
        let open = index + relative;
        index = open + 1;
        if (open > 0 && matches!(bytes[open - 1], b'$' | b'\\'))
            || bytes.get(open + 1) == Some(&b'$')
            || line_spans.iter().any(|(span_start, span_end, kind)| {
                matches!(
                    kind,
                    SyntaxKind::CODE | SyntaxKind::VERBATIM | SyntaxKind::LATEX_FRAGMENT
                ) && *span_start <= offset + open
                    && offset + open < *span_end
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
        let first = bytes[open + 1];
        let last = bytes[close - 1];
        let after = line[close + 1..].chars().next();
        if close > open + 1
            && !matches!(first, b' ' | b'\t' | b',' | b';' | b'.')
            && !matches!(last, b' ' | b'\t' | b',' | b'.')
            && after.is_none_or(|ch| ch.is_whitespace() || ch.is_ascii_punctuation())
        {
            line_spans.push((
                offset + open,
                offset + close + 1,
                SyntaxKind::LATEX_FRAGMENT,
            ));
            index = close + 1;
        }
    }
    line_spans.sort_unstable_by_key(|(start, end, _)| (*start, usize::MAX - *end));
    render_range(
        line,
        offset,
        offset..offset + line.len(),
        &line_spans,
        color,
        labels,
        "",
    )
}

/// Whether a LaTeX fragment is display math (`\\[...\\]` or `$$...$$`),
/// which gets its own row, rather than inline math within the paragraph.
fn is_display_fragment(fragment: &str) -> bool {
    fragment.starts_with("\\[") || fragment.starts_with("$$")
}

/// Multi-line LaTeX fragments and the renderer's position among them.
/// `cursor` only moves forward, so a document costs one pass over `ranges`.
/// `resume` is the end of a fragment that started on an earlier line; the
/// renderer skips source text before it.
struct DisplayMath<'a> {
    source: &'a str,
    ranges: &'a [Range],
    cursor: usize,
    resume: usize,
}

/// Render one line of body text. A LaTeX fragment that spans lines comes from
/// orgize, so it is bounded by its paragraph and never starts inside code or
/// verbatim. It is converted whole on the line where it starts, and
/// `math.resume` is set to its end so the caller skips the lines it covers.
/// Returns the text and whether a display fragment starts here.
fn org_text_with_display_math(
    line: &str,
    offset: usize,
    spans: &[InlineSpan],
    color: bool,
    labels: &StableHashMap<String, String>,
    math: &mut DisplayMath<'_>,
) -> (String, bool) {
    let end = offset + line.len();
    while math
        .ranges
        .get(math.cursor)
        .is_some_and(|range| range.1 <= offset)
    {
        math.cursor += 1;
    }
    let mut output = String::new();
    let mut display = false;
    let mut cursor = offset;
    while let Some(&(math_start, math_end)) =
        math.ranges.get(math.cursor).filter(|range| range.0 < end)
    {
        if math_start >= cursor {
            output.push_str(&inline_text(
                &line[cursor - offset..math_start - offset],
                cursor,
                spans,
                color,
                labels,
            ));
            let fragment = &math.source[math_start..math_end];
            display |= is_display_fragment(fragment);
            if color {
                output.push_str(ORG_LATEX_COLOR);
            }
            output.push_str(&latex::fragment(fragment));
            if color {
                output.push_str("\x1b[0m");
            }
            for _ in fragment.match_indices("\\label{") {
                append_anchor(&mut output, color, "");
            }
        }
        if math_end > end {
            math.resume = math_end;
            cursor = end;
            break;
        }
        cursor = cursor.max(math_end);
        math.cursor += 1;
    }
    if cursor < end {
        output.push_str(&inline_text(
            &line[cursor - offset..],
            cursor,
            spans,
            color,
            labels,
        ));
    }
    (output, display)
}

fn prettify_list_bullet(line: String, color: bool) -> String {
    let trimmed = line.trim_start_matches(' ');
    let indent = line.len() - trimmed.len();
    let (bullet, rest) = if let Some(rest) = trimmed.strip_prefix("- ") {
        ("–", rest)
    } else if let Some(rest) = trimmed.strip_prefix("+ ") {
        ("➤", rest)
    } else if let Some(rest) = trimmed.strip_prefix("* ") {
        ("•", rest)
    } else {
        return line;
    };
    let rest = if color
        && (rest.starts_with("[ ]") || rest.starts_with("[X]") || rest.starts_with("[-]"))
    {
        format!(
            "\x1b[1;38;2;123;194;117m{}\x1b[0m{}",
            &rest[..3],
            &rest[3..]
        )
    } else {
        rest.to_owned()
    };
    format!("{}{} {}", " ".repeat(indent), bullet, rest)
}

fn looks_like_numbered_list(line: &str) -> bool {
    let trimmed = line.trim_start();
    let digits = trimmed.bytes().take_while(u8::is_ascii_digit).count();
    digits > 0
        && matches!(
            trimmed.as_bytes().get(digits..digits + 2),
            Some(b". " | b") ")
        )
}

fn markdown_list_marker(line: &str) -> Option<(usize, usize)> {
    let indent = line.bytes().take_while(|byte| *byte == b' ').count();
    let rest = &line[indent..];
    if rest.starts_with("- ") || rest.starts_with("+ ") || rest.starts_with("* ") {
        return Some((indent, indent + 2));
    }
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    (digits > 0 && matches!(rest.as_bytes().get(digits..digits + 2), Some(b". " | b") ")))
        .then_some((indent, indent + digits + 2))
}

fn explicit_paragraph_break(line: &str, markdown: bool) -> usize {
    if markdown {
        let backslashes = line.bytes().rev().take_while(|byte| *byte == b'\\').count();
        usize::from(backslashes % 2 == 1)
    } else {
        usize::from(line.ends_with("\\\\")) * 2
    }
}

const DRAWER_COLOR: &str = "\x1b[38;2;98;104;110m";
const PROPERTY_KEY_COLOR: &str = "\x1b[38;2;85;85;85m";
const PROPERTY_VALUE_COLOR: &str = "\x1b[38;2;126;126;135m";
const LOGBOOK_ENTRY_COLOR: &str = "\x1b[38;2;177;180;183m";
const ORG_DATE_COLOR: &str = "\x1b[38;2;30;144;255m";

fn color_dates(text: &str, base: &str) -> String {
    let mut result = String::new();
    let mut cursor = 0;
    for (start, ch) in text.char_indices() {
        let close = match ch {
            '[' => ']',
            '<' => '>',
            _ => continue,
        };
        let Some(end) = text[start..].find(close).map(|end| start + end + 1) else {
            continue;
        };
        let candidate = &text[start + 1..end - 1];
        let bytes = candidate.as_bytes();
        if bytes.len() < 10
            || !bytes[..4].iter().all(u8::is_ascii_digit)
            || bytes[4] != b'-'
            || !bytes[5..7].iter().all(u8::is_ascii_digit)
            || bytes[7] != b'-'
            || !bytes[8..10].iter().all(u8::is_ascii_digit)
            || start < cursor
        {
            continue;
        }
        result.push_str(base);
        result.push_str(&text[cursor..start]);
        result.push_str(ORG_DATE_COLOR);
        result.push_str(&text[start..end]);
        result.push_str("\x1b[0m");
        cursor = end;
    }
    result.push_str(base);
    result.push_str(&text[cursor..]);
    if !base.is_empty() {
        result.push_str("\x1b[0m");
    }
    result
}

fn render_drawer_value(text: &str, base: &str, labels: &StableHashMap<String, String>) -> String {
    let mut rendered = String::new();
    let mut rest = text;
    while let Some(start) = rest.find("[[") {
        let after = &rest[start + 2..];
        let Some(end) = org_link_close(after) else {
            break;
        };
        rendered.push_str(&color_dates(&rest[..start], base));
        rendered.push_str(&link_labels(
            &rest[start..start + end + 4],
            0,
            &[],
            true,
            labels,
        ));
        rest = &after[end + 2..];
    }
    rendered.push_str(&color_dates(rest, base));
    rendered
}

fn render_drawer_line(
    line: &str,
    offset: usize,
    drawer: DrawerRange,
    color: bool,
    labels: &StableHashMap<String, String>,
) -> String {
    if !color {
        return line.to_owned();
    }
    let trimmed = line.trim_start();
    let leading = &line[..line.len() - trimmed.len()];
    if offset == drawer.start || trimmed.eq_ignore_ascii_case(":END:") {
        return format!("{leading}{DRAWER_COLOR}{trimmed}\x1b[0m");
    }
    if drawer.properties {
        if let Some(after_first) = trimmed.strip_prefix(':') {
            if let Some(end) = after_first.find(':') {
                let key_end = end + 2;
                return format!(
                    "{leading}{PROPERTY_KEY_COLOR}{}\x1b[0m{}",
                    &trimmed[..key_end],
                    render_drawer_value(&trimmed[key_end..], PROPERTY_VALUE_COLOR, labels)
                );
            }
        }
    }
    if let Some(value) = trimmed.strip_prefix("CLOCK:") {
        let base = if drawer.logbook {
            LOGBOOK_ENTRY_COLOR
        } else {
            PROPERTY_KEY_COLOR
        };
        return format!(
            "{leading}{base}CLOCK:\x1b[0m{}",
            render_drawer_value(
                value,
                if drawer.logbook {
                    LOGBOOK_ENTRY_COLOR
                } else {
                    ""
                },
                labels,
            )
        );
    }
    format!(
        "{leading}{}",
        render_drawer_value(
            trimmed,
            if drawer.logbook {
                LOGBOOK_ENTRY_COLOR
            } else {
                ""
            },
            labels,
        )
    )
}

/// Words for reflow: split at whitespace except no-break spaces, which keep
/// their neighbours on one row.
fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|ch: char| ch.is_whitespace() && !matches!(ch, '\u{a0}' | '\u{2007}' | '\u{202f}'))
        .filter(|word| !word.is_empty())
}

fn wrap_line(line: &str, width: usize, preserve: bool) -> Vec<String> {
    if preserve || visible_width(line) <= width || line.trim_start().starts_with('|') {
        return vec![line.to_owned()];
    }
    let indent = line.chars().take_while(|c| *c == ' ').count();
    let trimmed = line.trim_start();
    let hanging = if ["– ", "➤ ", "• "]
        .iter()
        .any(|marker| trimmed.starts_with(marker))
    {
        2
    } else {
        let digits = trimmed.bytes().take_while(u8::is_ascii_digit).count();
        if digits > 0
            && matches!(
                trimmed.as_bytes().get(digits..digits + 2),
                Some(b". " | b") ")
            )
        {
            digits + 2
        } else {
            0
        }
    };
    let prefix = " ".repeat((indent + hanging).min(width / 3));
    let mut out = Vec::new();
    let mut current = " ".repeat(indent);
    let mut active_style = String::new();
    // Track words, not `current.trim()`: a row continued inside a styled
    // span starts with an escape sequence but holds no word yet.
    let mut row_has_words = false;
    for word in words(line) {
        let separator = usize::from(row_has_words);
        if visible_width(&current) + visible_width(word) + separator > width && row_has_words {
            if !active_style.is_empty() {
                current.push_str("\x1b[0m");
            }
            out.push(current);
            current = prefix.clone();
            current.push_str(
                &active_style.replace("\x1b[1;4;38;2;81;175;239m", "\x1b[4;1;38;2;81;175;239m"),
            );
            row_has_words = false;
        }
        if row_has_words {
            current.push(' ');
        }
        current.push_str(word);
        row_has_words = true;
        update_active_sgr(&mut active_style, word);
    }
    if row_has_words {
        if !active_style.is_empty() {
            current.push_str("\x1b[0m");
        }
        out.push(current);
    }
    out
}

fn update_active_sgr(active: &mut String, text: &str) {
    let mut rest = text;
    while let Some(start) = rest.find("\x1b[") {
        let sequence = &rest[start..];
        let Some(end) = sequence.find('m') else { break };
        let code = &sequence[..=end];
        if code == "\x1b[0m" || code == "\x1b[m" {
            active.clear();
        } else {
            active.push_str(code);
        }
        rest = &sequence[end + 1..];
    }
}

/// A table cell with its tabs as single spaces. Byte offsets are unchanged,
/// and a tab has no fixed width inside a cell.
fn untab(text: &str) -> Cow<'_, str> {
    if text.contains('\t') {
        Cow::Owned(text.replace('\t', " "))
    } else {
        Cow::Borrowed(text)
    }
}

/// Expand tabs to spaces at 8-column stops measured from the start of the
/// row, so the row looks the same wherever the window draws it.
fn expand_tabs(row: &str) -> Cow<'_, str> {
    if !row.contains('\t') {
        return Cow::Borrowed(row);
    }
    let mut out = String::with_capacity(row.len() + 8);
    let mut rest = row;
    let mut column = 0;
    while let Some(tab) = rest.find('\t') {
        column += visible_width(&rest[..tab]);
        out.push_str(&rest[..tab]);
        let spaces = 8 - column % 8;
        out.extend(std::iter::repeat_n(' ', spaces));
        column += spaces;
        rest = &rest[tab + 1..];
    }
    out.push_str(rest);
    Cow::Owned(out)
}

/// Terminal columns of `text`, skipping SGR escapes. Text between escapes,
/// tabs and other ASCII controls is measured as one string, so emoji joined
/// by ZWJ, keycaps and variation selectors count as the glyph a terminal
/// draws; an all-ASCII stretch counts a column per byte. Controls are zero.
fn visible_width(text: &str) -> usize {
    let bytes = text.as_bytes();
    let mut count = 0;
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            0x1b => {
                index += 1;
                if bytes.get(index) == Some(&b'[') {
                    while index < bytes.len() && bytes[index] != b'm' {
                        index += 1;
                    }
                    index += 1;
                }
            }
            b'\t' => {
                count += 8 - count % 8;
                index += 1;
            }
            byte if byte < 0x20 || byte == 0x7f => index += 1,
            _ => {
                let end = bytes[index..]
                    .iter()
                    .position(|byte| *byte < 0x20 || *byte == 0x7f)
                    .map_or(bytes.len(), |relative| index + relative);
                count += stretch_width(&text[index..end]);
                index = end;
            }
        }
    }
    count
}

/// Width of text without controls. ASCII counts a column per byte; each
/// non-ASCII run is measured as a string together with one ASCII neighbour
/// on each side (a keycap `1` + U+FE0F, or a digit after a ZWJ), and runs
/// separated by a single ASCII byte are measured together. Two adjacent
/// printable ASCII bytes never join, so this equals the whole-string width.
fn stretch_width(stretch: &str) -> usize {
    if stretch.is_ascii() {
        return stretch.len();
    }
    let bytes = stretch.as_bytes();
    let mut count = 0;
    let mut index = 0;
    while index < bytes.len() {
        let Some(relative) = bytes[index..].iter().position(|byte| !byte.is_ascii()) else {
            count += bytes.len() - index;
            break;
        };
        let run = index + relative;
        let start = if run > index { run - 1 } else { run };
        count += start - index;
        let mut end = run;
        loop {
            while end < bytes.len() && !bytes[end].is_ascii() {
                end += 1;
            }
            if end + 1 < bytes.len() && !bytes[end + 1].is_ascii() {
                end += 1;
            } else {
                end = (end + 1).min(bytes.len());
                break;
            }
        }
        count += UnicodeWidthStr::width(&stretch[start..end]);
        index = end;
    }
    count
}

/// Whether `ch` joins the glyph before it: a zero-width joiner, a variation
/// selector or an emoji skin-tone modifier.
fn joins_previous(ch: char) -> bool {
    matches!(
        ch,
        '\u{200d}' | '\u{fe0e}' | '\u{fe0f}' | '\u{1f3fb}'..='\u{1f3ff}'
    )
}

fn push_formatted(
    out: &mut String,
    text: &str,
    width: usize,
    preserve: bool,
    color: bool,
    style: &str,
) -> usize {
    let pieces = wrap_line(text, width, preserve);
    let count = pieces.len();
    for piece in pieces {
        let piece = expand_tabs(&piece);
        if color && !style.is_empty() {
            out.push_str(style);
            out.push_str(&piece);
            out.push_str("\x1b[0m");
        } else {
            out.push_str(&piece);
        }
        out.push('\n');
    }
    count
}

#[derive(Default)]
struct Paragraph {
    text: String,
    word_sources: Vec<usize>,
    list_continuation_indent: Option<usize>,
}

impl Paragraph {
    fn append(&mut self, text: &str, source_line: usize, indent: usize) {
        if self.text.is_empty() {
            self.text.push_str(&" ".repeat(indent));
        } else {
            self.text.push(' ');
        }
        self.text.push_str(text.trim());
        self.word_sources
            .extend(std::iter::repeat_n(source_line, words(text).count()));
    }

    fn flush(
        &mut self,
        out: &mut String,
        source_first_lines: &mut Vec<Option<usize>>,
        source_lines: &mut Vec<Option<usize>>,
        width: usize,
    ) -> usize {
        if self.text.is_empty() {
            return 0;
        }
        let mut word_index = 0;
        let mut count = 0;
        for line in wrap_line(&self.text, width, false) {
            let first_word = word_index;
            word_index += words(&line).count();
            source_first_lines.push(self.word_sources.get(first_word).copied());
            source_lines.push(self.word_sources.get(word_index.saturating_sub(1)).copied());
            out.push_str(&line);
            out.push('\n');
            count += 1;
        }
        self.text.clear();
        self.word_sources.clear();
        self.list_continuation_indent = None;
        count
    }
}

const FRAME_COLOR: &str = "\x1b[38;2;98;104;110m";
const WRAP_SIGIL_COLOR: &str = "\x1b[38;2;68;72;78m";
const FRAME_BG: &str = "\x1b[48;2;26;29;36m";

fn syntax_set() -> &'static SyntaxSet {
    static SYNTAXES: OnceLock<SyntaxSet> = OnceLock::new();
    SYNTAXES.get_or_init(SyntaxSet::load_defaults_nonewlines)
}

fn theme_set() -> &'static ThemeSet {
    static THEMES: OnceLock<ThemeSet> = OnceLock::new();
    THEMES.get_or_init(ThemeSet::load_defaults)
}

fn install_worker_panic_hook() {
    static INSTALLED: Once = Once::new();
    INSTALLED.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if std::thread::current()
                .name()
                .is_some_and(is_expected_worker_panic)
            {
                return;
            }
            previous(info);
        }));
    });
}

/// Highlight workers catch their own panics (bat grammars can panic on valid
/// input) and fall back to plain text, so their panics are not reported.
fn is_expected_worker_panic(thread_name: &str) -> bool {
    thread_name.starts_with("ov-highlight-")
}

fn syntax_extension(language: &str) -> &str {
    match language {
        "sh" | "bash" | "shell" | "zsh" => "sh",
        "python" | "py" => "py",
        "emamux" | "emamux-py" => "py",
        "emamux-sh" => "sh",
        "emamux-sql" => "sql",
        "rust" | "rs" => "rs",
        "emacs-lisp" | "elisp" | "lisp" => "lisp",
        "javascript" | "js" => "js",
        "typescript" | "ts" => "ts",
        "nix" => "nix",
        "yaml" => "yaml",
        "markdown" | "md" => "md",
        "toml" => "toml",
        other => other,
    }
}

fn literal_target_ranges(source: &str) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    for (open, close) in [("(ref:", ")"), ("<<", ">>")] {
        let mut cursor = 0;
        while let Some(relative) = source[cursor..].find(open) {
            let start = cursor + relative;
            let content_start = start + open.len();
            let Some(relative_end) = source[content_start..].find(close) else {
                break;
            };
            let end = content_start + relative_end + close.len();
            if end > content_start + close.len()
                && !(open == "<<" && source[content_start..].starts_with('<'))
            {
                ranges.push((start, end));
            }
            cursor = end;
        }
    }
    ranges.sort_unstable();
    ranges
}

/// Undo Org's comma quoting of a block line: `,* x` shows as `* x` and
/// `,,#+y` as `,#+y`, as Org does when it exports the block.
fn comma_unescape(line: &str) -> Cow<'_, str> {
    let indent = line.len() - line.trim_start().len();
    let rest = &line[indent..];
    let after = rest.trim_start_matches(',');
    if rest.starts_with(',') && (after.starts_with('*') || after.starts_with("#+")) {
        Cow::Owned(format!("{}{}", &line[..indent], &rest[1..]))
    } else {
        Cow::Borrowed(line)
    }
}

struct CodeBlock {
    label: String,
    end_marker: String,
    width: usize,
    highlighter: Option<HighlightLines<'static>>,
    markdown: bool,
    fence: Option<(char, usize)>,
    fenced_highlighter: Option<HighlightLines<'static>>,
}

fn block_highlighter(language: &str) -> HighlightLines<'static> {
    let syntaxes = syntax_set();
    let syntax = syntaxes
        .find_syntax_by_extension(syntax_extension(language))
        .or_else(|| syntaxes.find_syntax_by_token(language))
        .unwrap_or_else(|| syntaxes.find_syntax_plain_text());
    HighlightLines::new(syntax, &theme_set().themes["base16-ocean.dark"])
}

fn block_link_labels(source: &str) -> (Cow<'_, str>, Vec<(usize, usize)>) {
    if !source.contains("[[") {
        return (Cow::Borrowed(source), Vec::new());
    }
    let mut display = String::with_capacity(source.len());
    let mut links = Vec::new();
    let mut cursor = 0;
    while let Some(relative) = source[cursor..].find("[[") {
        let start = cursor + relative;
        let Some(relative_end) = org_link_close(&source[start + 2..]) else {
            break;
        };
        let end = start + 2 + relative_end + 2;
        display.push_str(&source[cursor..start]);
        let raw = &source[start + 2..end - 2];
        let (target, raw_label) = raw.split_once("][").unwrap_or((raw, raw));
        let label = if raw_label.is_empty() {
            target
        } else {
            raw_label
        };
        let label_start = display.len();
        display.push_str(label);
        links.push((label_start, display.len()));
        cursor = end;
    }
    display.push_str(&source[cursor..]);
    (Cow::Owned(display), links)
}

impl CodeBlock {
    fn new(
        kind: &str,
        label: &str,
        syntax_language: Option<&str>,
        available_width: usize,
        color: bool,
    ) -> Self {
        let highlighter = syntax_language.filter(|_| color).map(block_highlighter);
        Self {
            label: label.to_owned(),
            end_marker: format!("#+end_{kind}"),
            width: available_width.max(8),
            highlighter,
            markdown: syntax_language.is_some_and(|lang| matches!(lang, "md" | "markdown")),
            fence: None,
            fenced_highlighter: None,
        }
    }

    fn border(&self, top: bool, color: bool) -> String {
        let middle = if top {
            let label = format!(" {} ", self.label);
            let label: String = label.chars().take(self.width.saturating_sub(4)).collect();
            let label_width = visible_width(&label);
            format!(
                "─{}{}",
                label,
                "─".repeat(self.width.saturating_sub(3 + label_width))
            )
        } else {
            "─".repeat(self.width.saturating_sub(2))
        };
        let (left, right) = if top { ('╭', '╮') } else { ('╰', '╯') };
        let line = format!("{left}{middle}{right}");
        if color {
            format!("{FRAME_BG}{FRAME_COLOR}{line}\x1b[0m")
        } else {
            line
        }
    }

    fn content(&mut self, source: &str, color: bool) -> Vec<String> {
        let source = comma_unescape(source);
        let source = source.as_ref();
        let trimmed = source.trim_start();
        let marker = trimmed.chars().next().unwrap_or(' ');
        let marker_len = trimmed.chars().take_while(|ch| *ch == marker).count();
        let is_fence = self.markdown && matches!(marker, '`' | '~') && marker_len >= 3;
        let closes_fence = is_fence
            && self.fence.is_some_and(|(open, len)| {
                open == marker && marker_len >= len && trimmed[marker_len..].trim().is_empty()
            });
        let opens_fence = is_fence && self.fence.is_none();
        let (display, links) = block_link_labels(source);
        let source = display.as_ref();
        let targets = color.then(|| literal_target_ranges(source));
        let segments = if self.fence.is_some() && !closes_fence {
            self.fenced_highlighter
                .as_mut()
                .or(self.highlighter.as_mut())
        } else {
            self.highlighter.as_mut()
        }
        .and_then(|highlighter| highlighter.highlight_line(source, syntax_set()).ok());
        if closes_fence {
            self.fence = None;
            self.fenced_highlighter = None;
        } else if opens_fence {
            self.fence = Some((marker, marker_len));
            let language = trimmed[marker_len..]
                .split_whitespace()
                .next()
                .unwrap_or("");
            self.fenced_highlighter =
                (!language.is_empty() && color).then(|| block_highlighter(language));
        }
        let mut rows = Vec::new();
        let mut content = String::new();
        let mut columns = 0;
        let mut active = None;
        let mut target_active = false;
        let mut target_cursor = 0;
        let mut link_active = false;
        let mut link_continuation = false;
        let mut link_cursor = 0;
        let mut byte_offset = 0;
        let capacity = self.width.saturating_sub(4).max(1);
        let plain = [(syntect::highlighting::Style::default(), source)];
        for (style, text) in segments.as_deref().unwrap_or(&plain) {
            for ch in text.chars() {
                while targets
                    .as_ref()
                    .and_then(|ranges| ranges.get(target_cursor))
                    .is_some_and(|(_, end)| *end <= byte_offset)
                {
                    target_cursor += 1;
                }
                let is_target = targets
                    .as_ref()
                    .and_then(|ranges| ranges.get(target_cursor))
                    .is_some_and(|(start, end)| *start <= byte_offset && byte_offset < *end);
                while links
                    .get(link_cursor)
                    .is_some_and(|(_, end)| *end <= byte_offset)
                {
                    link_cursor += 1;
                }
                let is_link = links
                    .get(link_cursor)
                    .is_some_and(|(start, end)| *start <= byte_offset && byte_offset < *end);
                let spaces = if ch == '\t' { 4 - columns % 4 } else { 0 };
                for _ in 0..spaces.max(1) {
                    let character = if spaces > 0 { ' ' } else { ch };
                    let char_width = character.width().unwrap_or(0);
                    if columns + char_width > capacity && columns > 0 {
                        rows.push(self.content_row(&content, columns, color));
                        content = if color {
                            format!("{WRAP_SIGIL_COLOR}↳\x1b[39m ")
                        } else {
                            "↳ ".to_owned()
                        };
                        columns = 2;
                        active = None;
                        target_active = false;
                        link_active = false;
                        link_continuation = is_link;
                    }
                    if color {
                        if is_link {
                            if !link_active {
                                content.push_str(if link_continuation {
                                    "\x1b[4;1;38;2;81;175;239m"
                                } else {
                                    "\x1b[1;4;38;2;81;175;239m"
                                });
                                link_active = true;
                                link_continuation = false;
                                target_active = false;
                            }
                        } else if is_target {
                            if !target_active {
                                content.push_str(ORG_TARGET_COLOR);
                                target_active = true;
                            }
                        } else if link_active
                            || target_active
                            || (segments.is_some() && active != Some(style.foreground))
                        {
                            if link_active {
                                content.push_str("\x1b[0m");
                                link_active = false;
                                active = None;
                            }
                            if segments.is_some() {
                                let Color { r, g, b, .. } = style.foreground;
                                content.push_str(&format!("\x1b[38;2;{r};{g};{b}m"));
                                active = Some(style.foreground);
                            } else {
                                content.push_str("\x1b[39m");
                            }
                            target_active = false;
                        }
                    }
                    content.push(character);
                    columns += char_width;
                }
                byte_offset += ch.len_utf8();
            }
        }
        rows.push(self.content_row(&content, columns, color));
        rows
    }

    fn content_row(&self, content: &str, columns: usize, color: bool) -> String {
        let padding = " ".repeat(self.width.saturating_sub(columns + 3));
        if color {
            format!("{FRAME_BG}{FRAME_COLOR}│\x1b[0m{FRAME_BG} {content}\x1b[0m{FRAME_BG}{padding}{FRAME_COLOR}│\x1b[0m")
        } else {
            format!("│ {content}{padding}│")
        }
    }
}

struct CodeHighlightCache {
    rows: Vec<String>,
    indent: String,
    kind: String,
    label: String,
    qualifier: String,
    render_width: usize,
    span: CodeBlockSpan,
    result: Option<mpsc::Receiver<Result<Vec<String>, String>>>,
    cancelled: Arc<AtomicBool>,
    finished: bool,
}

impl CodeHighlightCache {
    fn new(source: &str, span: CodeBlockSpan, render_width: usize) -> Self {
        let raw = &source[span.start_byte..span.end_byte];
        let header_len = raw.find('\n').map_or(raw.len(), |index| index + 1);
        let kind = raw[..header_len]
            .split_whitespace()
            .next()
            .and_then(|token| token.get(8..))
            .unwrap_or("src")
            .to_ascii_lowercase();
        let qualifier = raw[..header_len]
            .split_whitespace()
            .nth(1)
            .unwrap_or("text");
        let label = if matches!(kind.as_str(), "src" | "export") {
            qualifier.to_owned()
        } else {
            format!("{kind} {qualifier}")
        };
        let block = CodeBlock::new(
            &kind,
            &label,
            None,
            render_width.saturating_sub(span.indent),
            true,
        );
        let indent = " ".repeat(span.indent);
        let rows = vec![format!("{indent}{}", block.border(true, true))];
        Self {
            rows,
            indent,
            kind,
            label,
            qualifier: qualifier.to_owned(),
            render_width: render_width.saturating_sub(span.indent),
            span,
            result: None,
            cancelled: Arc::new(AtomicBool::new(false)),
            finished: false,
        }
    }

    fn line(&mut self, source: &str, row: usize) -> Option<&str> {
        if self.result.is_none() && !self.finished && row >= self.rows.len() {
            let (tx, rx) = mpsc::channel();
            let raw = source[self.span.start_byte..self.span.end_byte].to_owned();
            let qualifier = self.qualifier.clone();
            let kind = self.kind.clone();
            let label = self.label.clone();
            let indent = self.indent.clone();
            let width = self.render_width;
            let cancelled = Arc::clone(&self.cancelled);
            let started = thread::Builder::new()
                .name("ov-highlight-block".to_owned())
                .spawn(move || {
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        let mut block =
                            CodeBlock::new(&kind, &label, Some(&qualifier), width, true);
                        let mut rows = vec![format!("{indent}{}", block.border(true, true))];
                        let header_len = raw.find('\n').map_or(raw.len(), |index| index + 1);
                        let mut next_byte = header_len;
                        while next_byte < raw.len() && !cancelled.load(Ordering::Relaxed) {
                            let rest = &raw[next_byte..];
                            let raw_len = rest.find('\n').map_or(rest.len(), |index| index + 1);
                            let line = rest[..raw_len].trim_end_matches(['\r', '\n']);
                            if line.trim().eq_ignore_ascii_case(&block.end_marker) {
                                rows.push(format!("{indent}{}", block.border(false, true)));
                            } else {
                                rows.extend(
                                    block
                                        .content(line, true)
                                        .into_iter()
                                        .map(|visual| format!("{indent}{visual}")),
                                );
                            }
                            next_byte += raw_len;
                        }
                        rows
                    }))
                    .map_err(|_| "Syntax highlighting failed; showing plain text".to_owned());
                    if !cancelled.load(Ordering::Relaxed) {
                        let _ = tx.send(result);
                    }
                });
            if started.is_ok() {
                self.result = Some(rx);
            } else {
                self.finished = true;
            }
        }
        self.poll();
        debug_assert!(self.rows.len() <= self.span.end_row - self.span.start_row);
        self.rows.get(row).map(String::as_str)
    }

    fn poll(&mut self) -> bool {
        let Some(receiver) = &self.result else {
            return false;
        };
        match receiver.try_recv() {
            Ok(Ok(rows)) => {
                self.rows = rows;
                self.result = None;
                self.finished = true;
                true
            }
            Ok(Err(_)) => {
                self.result = None;
                self.finished = true;
                false
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                self.result = None;
                self.finished = true;
                false
            }
            Err(mpsc::TryRecvError::Empty) => false,
        }
    }

    fn waiting(&self) -> bool {
        self.result.is_some()
    }
}

impl Drop for CodeHighlightCache {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

/// Whether a table row is an Org rule such as `|---+---|` or `|---|---|`.
/// The Markdown projection rewrites GitHub delimiter rows into this form.
fn table_rule(line: &str) -> bool {
    line.trim().starts_with("|-")
}

fn table_cells(line: &str) -> Option<std::str::Split<'_, char>> {
    let trimmed = line.trim();
    let inner = trimmed.strip_prefix('|')?.strip_suffix('|')?;
    if table_rule(trimmed) {
        return None;
    }
    Some(inner.split('|'))
}

fn fit_table_widths(widths: &mut [usize], available: usize) {
    if widths.is_empty() {
        return;
    }
    let budget = available.saturating_sub(3 * widths.len() + 1);
    let mut low = 1;
    let mut high = widths.iter().copied().max().unwrap_or(1).max(1);
    while low < high {
        let cap = low + (high - low).div_ceil(2);
        if widths.iter().map(|width| (*width).min(cap)).sum::<usize>() <= budget {
            low = cap;
        } else {
            high = cap - 1;
        }
    }
    for width in widths {
        *width = (*width).min(low).max(1);
    }
}

#[repr(C)]
struct TableGroup {
    end_row: usize,
    width_start: usize,
    width_len: usize,
}

const _: () = assert!(std::mem::size_of::<TableGroup>() == 3 * std::mem::size_of::<usize>());

#[derive(Default)]
struct TableArena {
    rows: Vec<usize>,
    groups: Vec<TableGroup>,
    widths: Vec<usize>,
}

fn table_layouts(
    source: &str,
    structure: &OrgStructure,
    labels: &StableHashMap<String, String>,
    render_width: usize,
    center_width: usize,
) -> TableArena {
    let mut layouts = TableArena::default();
    let mut group = Vec::new();
    let mut widths_scratch = Vec::<usize>::new();
    let mut offset = 0;
    let excluded = &structure.excluded;
    let spans = &structure.inline;
    let headings = &structure.headings;
    let mut excluded_cursor = 0;
    let mut block_cursor = 0;
    let mut center_cursor = 0;
    let mut in_center = false;
    let mut flush_group = |group: &mut Vec<(usize, &str)>, centered: bool| {
        if group.is_empty() {
            return;
        }
        let widths = &mut widths_scratch;
        widths.clear();
        for (start, line) in group.iter() {
            if let Some(cells) = table_cells(line) {
                let mut cell_offset = *start + line.find('|').unwrap_or(0) + 1;
                for (index, cell) in cells.enumerate() {
                    if widths.len() <= index {
                        widths.push(0);
                    }
                    widths[index] = widths[index].max(visible_width(&inline_text(
                        &untab(cell.trim()),
                        cell_offset + cell.len() - cell.trim_start().len(),
                        spans,
                        false,
                        labels,
                    )));
                    cell_offset += cell.len() + 1;
                }
            }
        }
        let first = group[0].0;
        let indent = if centered {
            2
        } else {
            headings
                .before(first)
                .map_or(2, |heading| heading.level + 2)
        };
        let available = if centered { center_width } else { render_width };
        fit_table_widths(widths, available.saturating_sub(indent));
        if centered {
            let budget = available
                .saturating_sub(indent)
                .saturating_sub(3 * widths.len() + 1);
            let used = widths.iter().sum::<usize>();
            if let Some(last) = widths.last_mut() {
                *last += budget.saturating_sub(used);
            }
        }
        let width_start = layouts.widths.len();
        let width_len = widths.len();
        layouts.widths.extend_from_slice(widths);
        layouts.rows.extend(group.drain(..).map(|(start, _)| start));
        layouts.groups.push(TableGroup {
            end_row: layouts.rows.len(),
            width_start,
            width_len,
        });
    };
    for raw in source.split_inclusive('\n') {
        let line = raw.trim_end_matches(['\r', '\n']);
        let end = offset + raw.len();
        let hidden = excluded_overlaps(excluded, &mut excluded_cursor, offset, end);
        let in_source = block_at(&structure.blocks, &mut block_cursor, offset).is_some();
        if hidden || in_source || !line.trim_start().starts_with('|') {
            flush_group(&mut group, in_center);
        }
        in_center = block_at(&structure.centers, &mut center_cursor, offset).is_some();
        if !hidden
            && !in_source
            && (table_rule(line)
                || (line.trim_start().starts_with('|') && line.trim_end().ends_with('|')))
        {
            group.push((offset, line));
        }
        offset = end;
    }
    flush_group(&mut group, in_center);
    layouts
}

fn wrap_table_cell(content: &str, width: usize) -> Vec<String> {
    const LINK_STYLE: &str = "\x1b[1;4;38;2;81;175;239m";
    const LINK_CONTINUATION_STYLE: &str = "\x1b[4;1;38;2;81;175;239m";
    // Each glyph holds an index into `styles`, which grows only when the
    // active SGR style changes, so no string is copied per character.
    let mut styles: Vec<String> = vec![String::new()];
    let mut glyphs: Vec<(&str, usize, usize)> = Vec::new();
    let mut after_zwj = false;
    let mut previous_end = usize::MAX;
    let mut rest = content;
    let mut style = String::new();
    let mut style_index = 0;
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix("\x1b[") {
            if let Some(end) = after.find('m') {
                let escape = &rest[..end + 3];
                if escape == "\x1b[0m" {
                    style.clear();
                } else {
                    style.push_str(escape);
                }
                rest = &rest[end + 3..];
                if styles[style_index] != style {
                    style_index = styles
                        .iter()
                        .position(|known| *known == style)
                        .unwrap_or_else(|| {
                            styles.push(style.clone());
                            styles.len() - 1
                        });
                }
                continue;
            }
        }
        let ch = rest.chars().next().unwrap();
        let at = content.len() - rest.len();
        let end = at + ch.len_utf8();
        // Keep an emoji sequence together as one glyph when its parts are
        // adjacent in `content`; only joined sequences pay for string width.
        if (joins_previous(ch) || after_zwj) && previous_end == at && !glyphs.is_empty() {
            let (previous, _, width) = glyphs.last_mut().unwrap();
            let start = previous.as_ptr() as usize - content.as_ptr() as usize;
            *previous = &content[start..end];
            *width = UnicodeWidthStr::width(*previous);
        } else {
            glyphs.push((&content[at..end], style_index, ch.width().unwrap_or(0)));
        }
        after_zwj = ch == '\u{200d}';
        previous_end = end;
        rest = &content[end..];
    }
    let is_space = |glyph: &str| glyph.starts_with(char::is_whitespace);
    let mut rows = Vec::<Vec<(&str, usize, usize)>>::new();
    let mut current = Vec::<(&str, usize, usize)>::new();
    let mut columns = 0;
    for glyph in glyphs {
        let char_width = glyph.2;
        if columns + char_width > width && !current.is_empty() {
            if let Some(split) = current.iter().rposition(|(glyph, _, _)| is_space(glyph)) {
                if split > 0 {
                    let mut carry = current.split_off(split + 1);
                    current.pop();
                    rows.push(std::mem::take(&mut current));
                    let leading = carry
                        .iter()
                        .take_while(|(glyph, _, _)| is_space(glyph))
                        .count();
                    carry.drain(..leading);
                    current = carry;
                    columns = current.iter().map(|(_, _, width)| width).sum();
                } else {
                    rows.push(std::mem::take(&mut current));
                    columns = 0;
                }
            } else {
                rows.push(std::mem::take(&mut current));
                columns = 0;
            }
            if columns + char_width > width && !current.is_empty() {
                rows.push(std::mem::take(&mut current));
                columns = 0;
            }
        }
        if current.is_empty() && is_space(glyph.0) {
            continue;
        }
        columns += char_width;
        current.push(glyph);
    }
    if !current.is_empty() || rows.is_empty() {
        rows.push(current);
    }
    let mut previous_ended_link = false;
    rows.into_iter()
        .map(|row| {
            let mut rendered = String::new();
            let mut active = "";
            let continues_link = previous_ended_link
                && row
                    .first()
                    .is_some_and(|(_, style, _)| styles[*style].contains(LINK_STYLE));
            previous_ended_link = row
                .last()
                .is_some_and(|(_, style, _)| styles[*style].contains(LINK_STYLE));
            for (index, (ch, style, _)) in row.iter().enumerate() {
                let style = styles[*style].as_str();
                if style != active {
                    if !active.is_empty() {
                        rendered.push_str("\x1b[0m");
                    }
                    if index == 0 && continues_link {
                        rendered.push_str(&style.replacen(LINK_STYLE, LINK_CONTINUATION_STYLE, 1));
                    } else {
                        rendered.push_str(style);
                    }
                    active = style;
                }
                rendered.push_str(ch);
            }
            if !active.is_empty() {
                rendered.push_str("\x1b[0m");
            }
            rendered
        })
        .collect()
}

fn render_table_row(
    line: &str,
    offset: usize,
    widths: &[usize],
    spans: &[InlineSpan],
    color: bool,
    labels: &StableHashMap<String, String>,
) -> Vec<String> {
    let border = if color {
        "\x1b[38;2;98;104;110m│\x1b[0m"
    } else {
        "│"
    };
    let trimmed = line.trim();
    if table_cells(line).is_none() {
        let separator = if color { "\x1b[38;2;98;104;110m" } else { "" };
        let reset = if color { "\x1b[0m" } else { "" };
        return vec![format!(
            "{separator}├{}┤{reset}",
            widths
                .iter()
                .map(|width| "─".repeat(width + 2))
                .collect::<Vec<_>>()
                .join("┼")
        )];
    }
    let mut cells = table_cells(line).expect("checked above");
    let mut cell_offset = offset + line.find('|').unwrap_or(0) + 1;
    let mut wrapped = Vec::new();
    for width in widths {
        let cell = cells.next().unwrap_or("");
        let leading = cell.len() - cell.trim_start().len();
        let content = inline_text(
            &untab(cell.trim()),
            cell_offset + leading,
            spans,
            color,
            labels,
        );
        let right_align = cell.trim().bytes().any(|byte| byte.is_ascii_digit())
            && cell
                .trim()
                .chars()
                .all(|ch| ch.is_ascii_digit() || matches!(ch, '.' | '-' | '+' | ',' | '%'));
        wrapped.push((wrap_table_cell(&content, *width), right_align));
        cell_offset += cell.len() + 1;
    }
    debug_assert!(trimmed.starts_with('|'));
    let height = wrapped
        .iter()
        .map(|(lines, _)| lines.len())
        .max()
        .unwrap_or(1);
    (0..height)
        .map(|row| {
            let mut out = String::from(border);
            for (index, width) in widths.iter().enumerate() {
                let (lines, right_align) = &wrapped[index];
                let content = lines.get(row).map(String::as_str).unwrap_or("");
                let padding = width.saturating_sub(visible_width(content));
                out.push(' ');
                if *right_align {
                    out.push_str(&" ".repeat(padding));
                }
                out.push_str(content);
                if !*right_align {
                    out.push_str(&" ".repeat(padding));
                }
                out.push(' ');
                out.push_str(border);
            }
            out
        })
        .collect()
}

fn render_view(
    source: &str,
    width: usize,
    color: bool,
    folded: &HashSet<usize>,
    show_drawers: bool,
) -> RenderOutput {
    render_view_with_layout(
        source,
        width,
        color,
        folded,
        show_drawers,
        ParagraphLayout {
            fill_column: 80,
            markdown: false,
        },
    )
}

fn render_view_with_layout(
    source: &str,
    width: usize,
    color: bool,
    folded: &HashSet<usize>,
    show_drawers: bool,
    layout: ParagraphLayout,
) -> RenderOutput {
    render_view_with_source_highlighting(source, width, color, folded, show_drawers, true, layout)
}

fn render_view_with_source_highlighting(
    source: &str,
    width: usize,
    color: bool,
    folded: &HashSet<usize>,
    show_drawers: bool,
    highlight_source_blocks: bool,
    layout: ParagraphLayout,
) -> RenderOutput {
    let structure = visible_source(source, folded, show_drawers);
    let labels = custom_id_labels(source, &structure.headings);
    let fill_width = layout.width(width);
    let table_widths = table_layouts(
        source,
        &structure,
        &labels,
        width,
        width.saturating_mul(8) / 10,
    );
    let OrgStructure {
        excluded,
        headings,
        inline,
        drawers,
        latex_environments,
        blocks,
        centers,
        display_math,
    } = structure;
    let mut block_cursor = 0;
    let mut center_cursor = 0;
    let mut code_end_line = 0;
    let mut out = String::new();
    let mut rendered_headings = Vec::new();
    let mut source_first_lines = Vec::new();
    let mut source_lines = Vec::new();
    let mut code_blocks: Vec<CodeBlockSpan> = Vec::new();
    let mut active_code_span: Option<usize> = None;
    let mut row = 0;
    let mut offset = 0;
    let mut excluded_cursor = 0;
    let mut drawer_cursor = 0;
    let mut latex_cursor = 0;
    let mut blank_count = 0;
    let mut in_table = false;
    let mut last_visible_was_table = false;
    let mut table_row_cursor = 0;
    let mut table_group_cursor = 0;
    let mut heading_cursor = 0;
    let mut code: Option<CodeBlock> = None;
    let mut paragraph = Paragraph::default();
    let mut current_level = 0;
    let mut math = DisplayMath {
        source,
        ranges: &display_math,
        cursor: 0,
        resume: 0,
    };
    let mut display_pending = false;
    let mut in_center = false;
    for (source_index, raw) in source.split_inclusive('\n').enumerate() {
        let source_line = source_index + 1;
        let line = raw.trim_end_matches(['\r', '\n']);
        let line_end = offset + raw.len();
        let hidden = excluded_overlaps(&excluded, &mut excluded_cursor, offset, line_end);
        if hidden {
            in_table = false;
            let count = paragraph.flush(
                &mut out,
                &mut source_first_lines,
                &mut source_lines,
                fill_width,
            );
            row += count;
            offset = line_end;
            continue;
        }
        // Text covered by a multi-line LaTeX fragment was drawn on the line
        // where the fragment starts; draw only what follows its end.
        let mut line = line;
        let mut line_offset = offset;
        if math.resume > offset {
            let skip = (math.resume - offset).min(line.len());
            let last = math.resume <= offset + line.len();
            if display_pending && last {
                row += paragraph.flush(
                    &mut out,
                    &mut source_first_lines,
                    &mut source_lines,
                    fill_width,
                );
                display_pending = false;
            }
            let tail = &line[skip..];
            if tail.trim().is_empty() {
                offset = line_end;
                continue;
            }
            line = tail.trim_start();
            line_offset = offset + skip + (tail.len() - line.len());
            if !in_center {
                // The tail continues the fragment's paragraph: it is body
                // text, never a list item, table row, keyword or heading.
                let break_marker = explicit_paragraph_break(line, layout.markdown);
                let (text, display) = org_text_with_display_math(
                    &line[..line.len() - break_marker],
                    line_offset,
                    &inline,
                    color,
                    &labels,
                    &mut math,
                );
                if display {
                    row += paragraph.flush(
                        &mut out,
                        &mut source_first_lines,
                        &mut source_lines,
                        fill_width,
                    );
                    display_pending = true;
                }
                paragraph.append(&text, source_line, current_level + 1);
                if break_marker > 0 || layout.markdown && line.ends_with("  ") {
                    row += paragraph.flush(
                        &mut out,
                        &mut source_first_lines,
                        &mut source_lines,
                        fill_width,
                    );
                }
                blank_count = 0;
                last_visible_was_table = false;
                offset = line_end;
                continue;
            }
        }
        let center = block_at(&centers, &mut center_cursor, offset)
            .filter(|center| offset == center.begin || offset == center.end_line);
        if let Some(center) = center {
            row += paragraph.flush(
                &mut out,
                &mut source_first_lines,
                &mut source_lines,
                fill_width,
            );
            in_center = offset == center.begin;
            in_table = false;
            last_visible_was_table = false;
            blank_count = 0;
            offset = line_end;
            continue;
        }
        if table_widths.rows.get(table_row_cursor).copied() == Some(offset) {
            let group = &table_widths.groups[table_group_cursor];
            let widths =
                &table_widths.widths[group.width_start..group.width_start + group.width_len];
            table_row_cursor += 1;
            if table_row_cursor == group.end_row {
                table_group_cursor += 1;
            }
            let count = paragraph.flush(
                &mut out,
                &mut source_first_lines,
                &mut source_lines,
                fill_width,
            );
            row += count;
            if !in_table && last_visible_was_table && !out.ends_with("\n\n") {
                out.push('\n');
                source_first_lines.push(None);
                source_lines.push(None);
                row += 1;
            }
            in_table = true;
            last_visible_was_table = true;
            blank_count = 0;
            let indent = " ".repeat(current_level);
            for (index, visual) in render_table_row(line, offset, widths, &inline, color, &labels)
                .into_iter()
                .enumerate()
            {
                let mut rendered = String::new();
                if index == 0 {
                    rendered.push_str("  ");
                } else if color {
                    rendered.push_str(WRAP_SIGIL_COLOR);
                    rendered.push_str("↳\x1b[0m ");
                } else {
                    rendered.push_str("↳ ");
                }
                rendered.push_str(&visual);
                if in_center {
                    out.push_str(&" ".repeat(width.saturating_sub(visible_width(&rendered)) / 2));
                } else {
                    out.push_str(&indent);
                }
                out.push_str(&rendered);
                out.push('\n');
                source_first_lines.push(Some(source_line));
                source_lines.push(Some(source_line));
                row += 1;
            }
            offset = line_end;
            continue;
        }
        in_table = false;
        let trimmed = line.trim_start();
        let block_start = if code.is_none() {
            block_at(&blocks, &mut block_cursor, offset).filter(|block| block.begin == offset)
        } else {
            None
        };
        if block_start.is_some() || code.is_some() {
            last_visible_was_table = false;
            let count = paragraph.flush(
                &mut out,
                &mut source_first_lines,
                &mut source_lines,
                fill_width,
            );
            row += count;
            blank_count = 0;
            let indent = " ".repeat(current_level + 1);
            let is_end = code.is_some() && offset == code_end_line;
            if let Some(block) = block_start {
                code_end_line = block.end_line;
            }
            let lines = if let Some(block) = code.as_mut() {
                if is_end {
                    vec![block.border(false, color)]
                } else {
                    block.content(line, color)
                }
            } else {
                let kind = trimmed[8..]
                    .split_whitespace()
                    .next()
                    .unwrap_or("example")
                    .to_ascii_lowercase();
                let qualifier = line.split_whitespace().nth(1);
                let label = if matches!(kind.as_str(), "src" | "export") {
                    qualifier.unwrap_or(&kind).to_owned()
                } else if let Some(language) = qualifier {
                    format!("{kind} {language}")
                } else {
                    kind.clone()
                };
                let block = CodeBlock::new(
                    &kind,
                    &label,
                    qualifier.or((kind == "src").then_some("text")),
                    width.saturating_sub(indent.len()),
                    color && highlight_source_blocks,
                );
                let header = block.border(true, color);
                code = Some(block);
                if qualifier.is_some() && color && !highlight_source_blocks {
                    active_code_span = Some(code_blocks.len());
                    code_blocks.push(CodeBlockSpan {
                        start_row: row,
                        end_row: 0,
                        start_byte: offset,
                        end_byte: 0,
                        indent: current_level + 1,
                    });
                }
                vec![header]
            };
            for visual in lines {
                out.push_str(&indent);
                out.push_str(&visual);
                out.push('\n');
                source_first_lines.push(Some(source_line));
                source_lines.push(Some(source_line));
                row += 1;
            }
            if is_end {
                if let Some(index) = active_code_span.take() {
                    code_blocks[index].end_row = row;
                    code_blocks[index].end_byte = line_end;
                }
                code = None;
            }
            offset = line_end;
            continue;
        }
        if in_center {
            row += paragraph.flush(
                &mut out,
                &mut source_first_lines,
                &mut source_lines,
                fill_width,
            );
            let leading = line.len() - trimmed.len();
            let (text, _) = org_text_with_display_math(
                trimmed,
                line_offset + leading,
                &inline,
                color,
                &labels,
                &mut math,
            );
            if text.trim().is_empty() {
                out.push('\n');
                source_first_lines.push(Some(source_line));
                source_lines.push(Some(source_line));
                row += 1;
            } else {
                for visual in wrap_line(&text, fill_width, false) {
                    out.push_str(&" ".repeat(width.saturating_sub(visible_width(&visual)) / 2));
                    out.push_str(&visual);
                    out.push('\n');
                    source_first_lines.push(Some(source_line));
                    source_lines.push(Some(source_line));
                    row += 1;
                }
            }
            offset = line_end;
            continue;
        }
        let mut style = "";
        while headings
            .items
            .get(heading_cursor)
            .is_some_and(|heading| heading.offset < offset)
        {
            heading_cursor += 1;
        }
        let heading = headings
            .items
            .get(heading_cursor)
            .filter(|heading| heading.offset == offset);
        if heading.is_some() {
            heading_cursor += 1;
        }
        let is_heading = heading.is_some();
        while drawers
            .get(drawer_cursor)
            .is_some_and(|drawer| drawer.end <= offset)
        {
            drawer_cursor += 1;
        }
        let drawer = show_drawers
            .then(|| drawers.get(drawer_cursor))
            .flatten()
            .filter(|drawer| drawer.start <= offset && offset < drawer.end);
        while latex_environments
            .get(latex_cursor)
            .is_some_and(|range| range.1 <= offset)
        {
            latex_cursor += 1;
        }
        let in_latex = latex_environments
            .get(latex_cursor)
            .is_some_and(|range| range.0 <= offset && offset < range.1);
        let break_marker = explicit_paragraph_break(line, layout.markdown);
        let (text, preserve) = if let Some(heading) = heading {
            let level = heading.level;
            let title = headings.title(heading);
            let keyword = headings.keyword(heading, source);
            let face = heading.keyword.face();
            let title_start = heading.title_start;
            current_level = level;
            style = heading_style(level, face == Some("DONE"));
            let mut headline = String::new();
            for _ in 1..level {
                if color {
                    headline.push_str("\x1b[38;2;36;39;48m"); // org-hide
                }
                headline.push('*');
                if color {
                    headline.push_str("\x1b[0m");
                }
            }
            if color {
                headline.push_str(heading_style(level, false));
            }
            headline.push_str(heading_bullet(level, heading.keyword.as_str()));
            if color {
                headline.push_str("\x1b[0m");
                headline.push_str(style);
            }
            headline.push(' ');
            if let Some(word) = keyword {
                if color {
                    headline.push_str(todo_style(face.unwrap_or("")));
                }
                headline.push_str(word);
                if color {
                    headline.push_str("\x1b[0m");
                    headline.push_str(style);
                }
                headline.push(' ');
            }
            if heading.priority != 0 {
                if color {
                    headline.push_str(ORG_PRIORITY_COLOR);
                }
                headline.push_str("[#");
                headline.push(char::from(heading.priority));
                headline.push(']');
                if color {
                    headline.push_str("\x1b[0m");
                    headline.push_str(style);
                }
                headline.push(' ');
            }
            if keyword.is_none() {
                if let Some(rest) = title.strip_prefix("COMMENT ") {
                    if color {
                        headline.push_str(ORG_COMMENT_COLOR);
                    }
                    headline.push_str("COMMENT");
                    if color {
                        headline.push_str("\x1b[0m");
                        headline.push_str(style);
                    }
                    headline.push(' ');
                    headline.push_str(&inline_text(rest, title_start + 8, &inline, color, &labels));
                } else {
                    headline.push_str(&inline_text(title, title_start, &inline, color, &labels));
                }
            } else {
                headline.push_str(&inline_text(title, title_start, &inline, color, &labels));
            }
            let tags = headings.tags(heading);
            if !tags.is_empty() {
                headline.push_str("  ");
                if color {
                    headline.push_str(ORG_TAG_COLOR);
                }
                headline.push_str(tags);
                if color {
                    headline.push_str("\x1b[0m");
                }
            }
            if heading.folded {
                headline.push_str(" ⤷");
            }
            (headline, true)
        } else if let Some(drawer) = drawer {
            (
                render_drawer_line(line, offset, *drawer, color, &labels),
                false,
            )
        } else if in_latex {
            style = ORG_LATEX_COLOR;
            (latex::environment_line(line), true)
        } else if starts_ascii_ci(trimmed, "#+results:") {
            (line.to_owned(), false)
        } else if line.starts_with("#+") {
            let count = paragraph.flush(
                &mut out,
                &mut source_first_lines,
                &mut source_lines,
                fill_width,
            );
            row += count;
            offset = line_end;
            continue;
        } else {
            let body_line = &line[..line.len() - break_marker];
            let (body, display) = org_text_with_display_math(
                body_line,
                line_offset,
                &inline,
                color,
                &labels,
                &mut math,
            );
            if display {
                // Display math gets its own row: end the paragraph before it
                // now, and the one containing it at the fragment's last line.
                row += paragraph.flush(
                    &mut out,
                    &mut source_first_lines,
                    &mut source_lines,
                    fill_width,
                );
                display_pending = true;
            }
            // An escaped Markdown line is literal text: drop the escape and
            // do not turn a leading `*`, `-` or `+` into a bullet.
            if layout.markdown && trimmed.starts_with(document::MARKDOWN_PROSE_ESCAPE) {
                (body.replacen(document::MARKDOWN_PROSE_ESCAPE, "", 1), false)
            } else {
                (prettify_list_bullet(body, color), false)
            }
        };
        if starts_ascii_ci(trimmed, "#+results:") {
            style = PROPERTY_VALUE_COLOR;
        } else if line.trim_start().starts_with("# ") || line.trim() == "#" {
            style = ORG_COMMENT_COLOR;
        } else if line.starts_with(": ") {
            style = "\x1b[38;2;255;211;155m";
        }
        if text.trim().is_empty() {
            let count = paragraph.flush(
                &mut out,
                &mut source_first_lines,
                &mut source_lines,
                fill_width,
            );
            row += count;
            blank_count += 1;
            if blank_count <= 1 && !out.is_empty() {
                out.push('\n');
                source_first_lines.push(Some(source_line));
                source_lines.push(Some(source_line));
                row += 1;
            }
        } else {
            last_visible_was_table = false;
            blank_count = 0;
            let list_marker = layout
                .markdown
                .then(|| markdown_list_marker(line))
                .flatten();
            let list_continuation = layout.markdown
                && list_marker.is_none()
                && !preserve
                && style.is_empty()
                && drawer.is_none()
                && !text.starts_with('|')
                && !text.starts_with('>')
                && !text.starts_with("---")
                && paragraph.list_continuation_indent.is_some_and(|needed| {
                    let leading = line.bytes().take_while(|byte| *byte == b' ').count();
                    leading == 0 || leading >= needed
                });
            let normal_paragraph = style.is_empty()
                && !preserve
                && drawer.is_none()
                && !text.starts_with(' ')
                && !text.starts_with("– ")
                && !text.starts_with("➤ ")
                && !text.starts_with("• ")
                && !text.starts_with('|')
                && !text.starts_with('>')
                && !text.starts_with("---")
                && !looks_like_numbered_list(line);
            if let Some((source_indent, continuation_indent)) = list_marker
                .filter(|_| !preserve && style.is_empty() && drawer.is_none() && !is_heading)
            {
                row += paragraph.flush(
                    &mut out,
                    &mut source_first_lines,
                    &mut source_lines,
                    fill_width,
                );
                paragraph.append(&text, source_line, current_level + 1 + source_indent);
                paragraph.list_continuation_indent = Some(continuation_indent);
                if break_marker > 0 || line.ends_with("  ") {
                    row += paragraph.flush(
                        &mut out,
                        &mut source_first_lines,
                        &mut source_lines,
                        fill_width,
                    );
                }
            } else if list_continuation {
                paragraph.append(&text, source_line, 0);
                if break_marker > 0 || line.ends_with("  ") {
                    row += paragraph.flush(
                        &mut out,
                        &mut source_first_lines,
                        &mut source_lines,
                        fill_width,
                    );
                }
            } else if normal_paragraph {
                if paragraph.list_continuation_indent.is_some() {
                    row += paragraph.flush(
                        &mut out,
                        &mut source_first_lines,
                        &mut source_lines,
                        fill_width,
                    );
                }
                paragraph.append(&text, source_line, current_level + 1);
                if break_marker > 0 || layout.markdown && line.ends_with("  ") {
                    let count = paragraph.flush(
                        &mut out,
                        &mut source_first_lines,
                        &mut source_lines,
                        fill_width,
                    );
                    row += count;
                }
            } else {
                let count = paragraph.flush(
                    &mut out,
                    &mut source_first_lines,
                    &mut source_lines,
                    fill_width,
                );
                row += count;
                if let Some(heading) = heading {
                    rendered_headings.push(HeadingRow {
                        row,
                        offset,
                        level: heading.level,
                        title: headings.title(heading).to_owned(),
                    });
                }
                let indented = if is_heading {
                    text
                } else {
                    " ".repeat(current_level + 1) + &text
                };
                let line_width = if is_heading || drawer.is_some() || in_latex {
                    width
                } else {
                    fill_width
                };
                let count = push_formatted(&mut out, &indented, line_width, preserve, color, style);
                source_first_lines.extend(std::iter::repeat_n(Some(source_line), count));
                source_lines.extend(std::iter::repeat_n(Some(source_line), count));
                row += count;
            }
        }
        offset = line_end;
    }
    paragraph.flush(
        &mut out,
        &mut source_first_lines,
        &mut source_lines,
        fill_width,
    );
    if let Some(index) = active_code_span {
        code_blocks[index].end_row = row;
        code_blocks[index].end_byte = source.len();
    }
    let text = out.trim_end_matches('\n').to_owned() + "\n";
    source_first_lines.resize(text.lines().count(), None);
    source_first_lines.truncate(text.lines().count());
    source_lines.resize(text.lines().count(), None);
    source_lines.truncate(text.lines().count());
    RenderOutput {
        text,
        headings: rendered_headings,
        source_first_lines,
        source_lines,
        code_blocks,
    }
}

fn render(source: &str, width: usize, color: bool) -> String {
    render_view(source, width, color, &HashSet::new(), false).text
}

fn document_title(source: &str) -> Option<String> {
    let mut in_block = false;
    for line in source.lines() {
        let trimmed = line.trim();
        if starts_ascii_ci(trimmed, "#+begin_") {
            in_block = true;
        } else if starts_ascii_ci(trimmed, "#+end_") {
            in_block = false;
        } else if !in_block {
            if let Some((keyword, value)) = trimmed.split_once(':') {
                if keyword.eq_ignore_ascii_case("#+title") && !value.trim().is_empty() {
                    return Some(value.trim().to_owned());
                }
            }
        }
    }
    None
}

/// Renders an Org title's inline markup (links show their label, emphasis
/// markers go) as plain text on one line. A leading word keeps the renderer
/// from reading a title such as `* x` or `- x` as a heading or list item.
fn plain_title_text(title: &str) -> String {
    let width = title.len() + 80;
    let rendered = render_view_with_layout(
        &format!("x {title}"),
        width,
        false,
        &HashSet::new(),
        false,
        ParagraphLayout {
            fill_column: width,
            markdown: false,
        },
    )
    .text;
    let text = rendered
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    text.strip_prefix('x')
        .map_or(text.as_str(), str::trim)
        .to_owned()
}

fn display_path(path: &Path) -> String {
    let absolute = path.canonicalize().unwrap_or_else(|_| {
        env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    });
    if let Some(root) = absolute.ancestors().find(|candidate| {
        candidate.join(".git").exists()
            || (candidate.join("notes").is_dir() && candidate.join("AGENTS.md").is_file())
    }) {
        if let Ok(relative) = absolute.strip_prefix(root) {
            return input_safety::sanitize_label_owned(relative.display().to_string());
        }
    }
    display_home_path(&absolute)
}

/// Abbreviate only absolute paths. This is for display; keep the original
/// `Path` for loading, links, and history.
/// A path for display: relative to `$HOME` when below it, with terminal
/// controls in file names replaced (see `input_safety::sanitize_label`).
fn display_home_path(path: &Path) -> String {
    input_safety::sanitize_label_owned(home_relative_path(path))
}

fn home_relative_path(path: &Path) -> String {
    if path.is_absolute() {
        if let Some(home) = env::var_os("HOME") {
            if let Ok(relative) = path.strip_prefix(Path::new(&home)) {
                return if relative.as_os_str().is_empty() {
                    "~".to_owned()
                } else {
                    format!("~/{}", relative.display())
                };
            }
        }
    }
    path.display().to_string()
}

fn render_document(source: &str, path: &Path, width: usize, color: bool) -> String {
    let title = document_title(source);
    let filename = display_path(path);
    let body = render_view_with_layout(
        source,
        width,
        color,
        &HashSet::new(),
        false,
        ParagraphLayout::for_path(path),
    )
    .text;
    match (color, title) {
        (true, Some(title)) => format!(
            "\x1b[1;38;2;197;123;219m{title}\x1b[0m\n\x1b[2m{filename}\x1b[0m\n\n{}",
            body
        ),
        (false, Some(title)) => format!("{title}\n{filename}\n\n{body}"),
        (true, None) => format!("\x1b[2m{filename}\x1b[0m\n\n{}", body),
        (false, None) => format!("{filename}\n\n{body}"),
    }
}

fn is_view_alias(program: &str) -> bool {
    matches!(
        Path::new(program)
            .file_name()
            .and_then(|name| name.to_str()),
        Some("org-view" | "ov")
    )
}

#[derive(Debug, Parser)]
#[command(
    name = "org-view",
    version,
    about = "Read-only Org and Markdown preview and outline explorer"
)]
struct Cli {
    /// Org, Markdown, or source file to open
    #[arg(value_name = "FILE")]
    file: Option<PathBuf>,
    /// Render to stdout instead of opening the interactive explorer
    #[arg(long, conflicts_with = "tui")]
    print: bool,
    /// Render uncolored text to stdout
    #[arg(long, conflicts_with = "tui")]
    plain: bool,
    /// Open the interactive explorer, including through c-org-preview
    #[arg(long, conflicts_with_all = ["print", "plain", "bench"])]
    tui: bool,
    /// Start at a raw line, Org ID, <<anchor>>, or matching heading (use line:, id:, heading: to disambiguate)
    #[arg(long, value_name = "TARGET", conflicts_with_all = ["search", "bench"])]
    jump: Option<String>,
    /// Open with incremental search active and this query entered
    #[arg(long, value_name = "QUERY", conflicts_with_all = ["jump", "print", "plain", "bench"])]
    search: Option<String>,
    /// Print the heading or source-symbol tree and exit
    #[arg(long, conflicts_with_all = ["tui", "search", "bench"])]
    tree: bool,
    /// Narrow to the jump target's heading; interactive or printable
    #[arg(long, requires = "jump", conflicts_with = "bench")]
    zoom: bool,
    /// Static preview width in terminal columns
    #[arg(long, value_name = "COLUMNS")]
    width: Option<usize>,
    /// Preferred paragraph width for Org and Markdown (capped at the viewport)
    #[arg(long, value_name = "COLUMNS", value_parser = parse_fill_column)]
    fill_column: Option<usize>,
    /// Org paragraph width, overriding --fill-column
    #[arg(long, value_name = "COLUMNS", value_parser = parse_fill_column)]
    org_fill_column: Option<usize>,
    /// Markdown paragraph width, overriding --fill-column
    #[arg(long, value_name = "COLUMNS", value_parser = parse_fill_column)]
    markdown_fill_column: Option<usize>,
    /// Time N plain renders (default: 1000)
    #[arg(long, value_name = "N", num_args = 0..=1, default_missing_value = "1000", conflicts_with = "tui")]
    bench: Option<usize>,
}

/// Whether the static preview is coloured. `--plain` never is; `--print` is
/// when stdout is a terminal or `CLICOLOR_FORCE` is set to anything but `0`
/// (how benchmarks measure the coloured path on a pipe). Without either flag
/// (the `c-org-preview` form that fzf runs with stdout on a pipe) the preview
/// stays coloured.
fn preview_color(print: bool, plain: bool, terminal: bool, forced: bool) -> bool {
    !plain && (!print || terminal || forced)
}

fn color_forced() -> bool {
    env::var_os("CLICOLOR_FORCE").is_some_and(|value| !value.is_empty() && value != "0")
}

fn parse_fill_column(value: &str) -> Result<usize, String> {
    let column = value.parse::<usize>().map_err(|error| error.to_string())?;
    (column >= 20)
        .then_some(column)
        .ok_or_else(|| "fill column must be at least 20".to_owned())
}

/// The file to view, as an absolute path so link, editor and Git lookups do
/// not depend on a bare relative name such as `x.org` having a parent.
fn resolve_input_path(path: &Path, target: Option<&tui::InitialTarget>) -> io::Result<PathBuf> {
    let path = &std::path::absolute(path)?;
    if !path.is_dir() {
        return Ok(path.to_owned());
    }
    let Some(tui::InitialTarget::Jump(tui::JumpTarget::Id(id))) = target else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "a directory needs --jump id:ORG-ID",
        ));
    };
    // Search every Org file, including hidden and ignored ones, so an ID is
    // found wherever it lives and duplicates cannot hide from the check.
    let output = Command::new("rg")
        .args([
            "--no-config",
            "--no-ignore",
            "--hidden",
            "--glob-case-insensitive",
            "--files-with-matches",
            "--null",
            "--fixed-strings",
            "--glob",
            "*.org",
            "--glob",
            "*.org_archive",
            "--glob",
            "!.git",
            "--",
        ])
        .arg(id)
        .arg(path)
        .output()
        .map_err(|error| {
            io::Error::new(error.kind(), format!("directory lookup needs rg: {error}"))
        })?;
    // Exit code 2 means some path could not be read; matches found elsewhere
    // still count.
    let partial = output.status.code() == Some(2) && !output.stdout.is_empty();
    if !output.status.success() && output.status.code() != Some(1) && !partial {
        return Err(io::Error::other(format!(
            "rg failed while searching {}: {}",
            display_home_path(path),
            input_safety::external_message(&output.stderr)
        )));
    }
    let mut found = Vec::new();
    for candidate in output
        .stdout
        .split(|byte| *byte == 0)
        .filter(|bytes| !bytes.is_empty())
    {
        let candidate = PathBuf::from(OsString::from_vec(candidate.to_vec()));
        let bytes = fs::read(&candidate).map_err(|error| {
            io::Error::new(
                error.kind(),
                format!("{}: {error}", display_home_path(&candidate)),
            )
        })?;
        if tui::org_id_in_file(&String::from_utf8_lossy(&bytes), id)? {
            found.push(candidate);
        }
    }
    found.sort();
    match found.len() {
        0 => Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("Org ID {id:?} not found below {}", display_home_path(path)),
        )),
        1 => Ok(found.remove(0)),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "Org ID {id:?} occurs in more than one file below {}: {}",
                display_home_path(path),
                found
                    .iter()
                    .map(|file| display_home_path(file))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        )),
    }
}

fn main() {
    install_worker_panic_hook();
    let program = env::args().next().unwrap_or_default();
    let args = Cli::parse();
    let default_fill = args.fill_column.unwrap_or(80);
    let _ = FILL_COLUMNS.set(FillColumns {
        org: args.org_fill_column.unwrap_or(default_fill),
        markdown: args.markdown_fill_column.unwrap_or(default_fill),
    });
    let Some(input_file) = args.file.as_ref() else {
        if args.print
            || args.plain
            || args.tree
            || args.jump.is_some()
            || args.search.is_some()
            || args.zoom
            || args.bench.is_some()
        {
            eprintln!("org-view: this option needs a FILE");
            process::exit(2);
        }
        let directory = env::current_dir().unwrap_or_else(|error| {
            eprintln!("org-view: could not read current directory: {error}");
            process::exit(1);
        });
        if let Err(error) = tui::run_file_picker(&directory) {
            eprintln!("org-view: {error}");
            process::exit(1);
        }
        return;
    };
    let width = args
        .width
        .or_else(|| {
            env::var("FZF_PREVIEW_COLUMNS")
                .ok()
                .and_then(|value| value.parse::<usize>().ok())
                .map(|columns| columns.saturating_sub(4))
        })
        .unwrap_or(76)
        .max(12);
    let initial_target = args
        .jump
        .as_deref()
        .map(tui::parse_jump)
        .transpose()
        .unwrap_or_else(|error| {
            eprintln!("org-view: {error}");
            process::exit(2);
        })
        .map(tui::InitialTarget::Jump)
        .or_else(|| args.search.clone().map(tui::InitialTarget::Search));
    if args.jump.is_some() && (args.print || args.plain) && !args.zoom && !args.tree {
        eprintln!("org-view: --jump with --print/--plain needs --zoom or --tree");
        process::exit(2);
    }
    let print_view = args.tree || args.zoom && (args.print || args.plain);
    let interactive = !print_view
        && (args.tui
            || initial_target.is_some()
            || (is_view_alias(&program) && !args.print && !args.plain && args.bench.is_none()));
    let file = resolve_input_path(input_file, initial_target.as_ref()).unwrap_or_else(|error| {
        eprintln!("org-view: {error}");
        process::exit(2);
    });
    if ViewKind::of(&file) == ViewKind::Source {
        let mut bytes = input_safety::read_text_bytes(&file).unwrap_or_else(|error| {
            eprintln!("{}: {error}", display_home_path(&file));
            process::exit(1);
        });
        input_safety::sanitize_bytes(&mut bytes);
        if args.tree {
            let symbols = source_outline::parse(&file, &bytes);
            let mut output = io::stdout().lock();
            for symbol in symbols {
                if let Err(error) = writeln!(
                    output,
                    "{:>5} {}{}",
                    symbol.line,
                    "  ".repeat(symbol.depth.min(20)),
                    symbol.label
                ) {
                    if error.kind() != io::ErrorKind::BrokenPipe {
                        eprintln!("org-view: {error}");
                        process::exit(1);
                    }
                    break;
                }
            }
        } else if args.zoom && (args.print || args.plain) {
            let symbols = source_outline::parse(&file, &bytes);
            let selection = match initial_target.as_ref() {
                Some(tui::InitialTarget::Jump(tui::JumpTarget::Heading(query))) => {
                    source_outline::resolve_symbol(&symbols, &format!("heading:{query}"))
                        .unwrap_or_else(|error| {
                            eprintln!("org-view: {error}");
                            process::exit(2)
                        })
                }
                Some(tui::InitialTarget::Jump(tui::JumpTarget::Line(line))) => {
                    symbols.iter().rposition(|symbol| symbol.line <= *line)
                }
                _ => None,
            }
            .unwrap_or_else(|| {
                eprintln!("org-view: no source symbol matches --jump");
                process::exit(2)
            });
            let current = &symbols[selection];
            let end = symbols
                .iter()
                .skip(selection + 1)
                .find(|symbol| symbol.depth <= current.depth)
                .map_or(
                    bytes.iter().filter(|byte| **byte == b'\n').count() + 1,
                    |symbol| symbol.line,
                );
            let mut output = io::stdout();
            for (index, line) in bytes.split_inclusive(|byte| *byte == b'\n').enumerate() {
                if index + 1 >= current.line && index + 1 < end {
                    if let Err(error) = output.write_all(line) {
                        if error.kind() != io::ErrorKind::BrokenPipe {
                            eprintln!("org-view: {error}");
                            process::exit(1);
                        }
                        break;
                    }
                }
            }
        } else if interactive {
            if let Err(error) = tui::run_source(&file, initial_target) {
                eprintln!("org-view: {error}");
                process::exit(1);
            }
        } else if args.plain || args.print {
            if let Err(error) = io::stdout().write_all(&bytes) {
                if error.kind() != io::ErrorKind::BrokenPipe {
                    eprintln!("org-view: {error}");
                    process::exit(1);
                }
            }
        } else {
            let mut printer = bat::PrettyPrinter::new();
            printer
                .input(bat::Input::from_bytes(&bytes).name(&file))
                .line_numbers(false)
                .header(false);
            if let Err(error) = printer.print() {
                eprintln!("org-view: {error}");
                process::exit(1);
            }
        }
        return;
    }
    let raw_source = input_safety::read_text_bytes(&file)
        .and_then(|bytes| String::from_utf8(bytes).map_err(io::Error::other))
        .unwrap_or_else(|error| {
            eprintln!("{}: {error}", display_home_path(&file));
            process::exit(1);
        });
    let source = document::OutlineDocument::from_source(ViewKind::of(&file), &raw_source, &file);
    if print_view {
        let color = args.print
            && preview_color(true, args.plain, io::stdout().is_terminal(), color_forced());
        let result = if args.tree {
            tui::print_tree(&source, width, initial_target, args.zoom, color)
        } else {
            tui::print_zoomed_contents(&source, &file, width, initial_target, color)
        };
        match result {
            Ok(tree) => {
                if let Err(error) = io::stdout().write_all(tree.as_bytes()) {
                    if error.kind() != io::ErrorKind::BrokenPipe {
                        eprintln!("failed to write tree: {error}");
                        process::exit(1);
                    }
                }
            }
            Err(error) => {
                eprintln!("org-view: {error}");
                process::exit(2);
            }
        }
    } else if interactive {
        if let Err(error) = tui::run(&source, &file, initial_target, args.zoom) {
            eprintln!("org-view: {error}");
            process::exit(1);
        }
    } else if let Some(bench) = args.bench {
        let start = Instant::now();
        for _ in 0..bench {
            let _ = render(&source, width, false);
        }
        eprintln!(
            "{} renders in {:.3} ms",
            bench,
            start.elapsed().as_secs_f64() * 1000.0
        );
    } else if let Err(error) = io::stdout().write_all(
        ViewKind::of(&file)
            .render_preview(
                &source,
                &file,
                width,
                preview_color(
                    args.print,
                    args.plain,
                    io::stdout().is_terminal(),
                    color_forced(),
                ),
            )
            .as_bytes(),
    ) {
        if error.kind() != io::ErrorKind::BrokenPipe {
            eprintln!("failed to write preview: {error}");
            process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        display_home_path, display_path, is_view_alias, preview_color, render, render_document,
        render_view, render_view_with_layout, resolve_input_path,
        tui::{InitialTarget, JumpTarget},
        visible_width, Cli, ParagraphLayout, ViewKind,
    };
    use clap::Parser;
    use std::collections::HashSet;
    use std::fs;
    use std::path::Path;

    #[test]
    fn javascript_org_source_block_highlights_without_regex_panic() {
        let source = "#+begin_src js\nexport const x = 1;\nfunction hello(name) { return `Hi ${name}`; }\n#+end_src\n";
        let output = render(source, 80, true);
        assert!(output.contains("hello"));
        assert!(output.contains("\x1b[38;2;"));
    }

    #[test]
    fn print_is_coloured_only_on_a_terminal() {
        assert!(preview_color(true, false, true, false));
        assert!(!preview_color(true, false, false, false));
        assert!(preview_color(true, false, false, true));
        assert!(!preview_color(true, true, true, true));
        assert!(!preview_color(false, true, true, false));
        assert!(preview_color(false, false, false, false));
    }

    #[test]
    fn wrapping_inside_a_styled_span_adds_no_space_or_word() {
        let source = "* T\nalpha *bold words that keep going past the edge* beta\ngamma delta epsilon zeta eta theta\n";
        let view = render_view(source, 24, true, &HashSet::new(), false);
        let plain: Vec<String> = view.text.lines().map(crate::tui::strip_ansi).collect();
        for row in &plain[1..] {
            assert!(
                row.starts_with("  ") && !row.starts_with("   "),
                "{plain:?}"
            );
        }
        let gamma = plain.iter().position(|row| row.contains("gamma")).unwrap();
        assert_eq!(view.source_lines[gamma], Some(3), "{plain:?}");
        let last = plain.len() - 1;
        assert_eq!(view.source_first_lines[last], Some(3), "{plain:?}");
    }

    #[test]
    fn minor_rendering_fixes() {
        // A link without a description to a CUSTOM_ID shows the heading.
        let source = "* Target\n:PROPERTIES:\n:CUSTOM_ID: here\n:END:\nSee [[#here]].\n";
        assert!(render(source, 80, false).contains("See Target."));
        // Tabs expand from the row start; table cells treat them as spaces.
        assert_eq!(super::expand_tabs("ab\tc"), "ab      c");
        assert_eq!(
            super::expand_tabs("\x1b[1mab\x1b[0m\tc"),
            "\x1b[1mab\x1b[0m      c"
        );
        let table = render("* T\n| a\tb | c |\n| d | e |\n", 80, false);
        assert!(table.contains("│ a b │ c │"), "{table}");
        // No-break spaces keep their words on one row.
        let nbsp = render("* T\nword word word 10\u{a0}km more\n", 21, false);
        assert!(
            nbsp.lines().any(|row| row.trim() == "10\u{a0}km more"),
            "{nbsp}"
        );
        // Emoji sequences measure as the one glyph a terminal draws.
        assert_eq!(visible_width("👨\u{200d}👩\u{200d}👧"), 2);
        assert_eq!(visible_width("👍🏽"), 2);
        let emoji = render(
            "* T\n| 👨\u{200d}👩\u{200d}👧 | x |\n| ab | y |\n",
            80,
            false,
        );
        let rows: Vec<_> = emoji.lines().filter(|row| row.contains('│')).collect();
        assert_eq!(visible_width(rows[0]), visible_width(rows[1]), "{emoji}");
        // File TODO keywords, priorities and tags are shown.
        let todo = render(
            "#+TODO: NEXT(n) | FIXED\n* NEXT [#B] Custom :ops:\n* FIXED Done one\n",
            80,
            false,
        );
        assert!(todo.contains("NEXT [#B] Custom  :ops:"), "{todo}");
        assert!(todo.contains("◉ FIXED Done one"), "{todo}");
        let view = render_view(
            "#+TODO: NEXT | FIXED\n* FIXED Done one\n",
            80,
            true,
            &HashSet::new(),
            false,
        );
        assert!(
            view.text.contains("\x1b[38;2;153;153;153m"),
            "done custom keyword dims the heading"
        );
    }

    #[test]
    fn visible_width_fast_path_matches_string_width() {
        // Reference: unicode-width over the text between ASCII controls,
        // which count as zero columns and join nothing.
        let reference = |text: &str| {
            text.split(|ch: char| ch.is_ascii_control())
                .map(unicode_width::UnicodeWidthStr::width)
                .sum::<usize>()
        };
        assert_eq!(visible_width("1\u{fe0f}\u{20e3}"), 2);
        assert_eq!(visible_width("#\u{fe0f}"), reference("#\u{fe0f}"));
        let alphabet = [
            "a",
            "Z",
            " ",
            "#",
            "*",
            "1",
            "\u{7}",
            "\r",
            "\u{7f}",
            "\u{fe0f}",
            "\u{20e3}",
            "\u{200d}",
            "👨",
            "👍",
            "\u{1f3fd}",
            "界",
            "e\u{301}",
            "\u{a0}",
            "é",
            "☺",
        ];
        let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
        for _ in 0..5000 {
            let mut text = String::new();
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            for _ in 0..(seed >> 60) as usize + 1 {
                seed = seed
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                text.push_str(alphabet[(seed >> 33) as usize % alphabet.len()]);
            }
            assert_eq!(visible_width(&text), reference(&text), "{text:?}");
        }
    }

    #[test]
    fn terminal_width_counts_wide_and_combining_characters() {
        assert_eq!(visible_width("A界e\u{301}"), 4);
        assert_eq!(visible_width("\x1b[1m界\x1b[0m"), 2);
        assert_eq!(visible_width("a\tb"), 9);
        assert_eq!(visible_width("a\r"), 1);
    }

    #[test]
    fn standalone_aliases_default_to_the_interactive_viewer() {
        assert!(is_view_alias("/nix/profile/bin/org-view"));
        assert!(is_view_alias("ov"));
        assert!(!is_view_alias("c-org-preview"));
        assert!(Cli::try_parse_from(["ov"]).unwrap().file.is_none());
        let args = Cli::try_parse_from(["ov", "example.org", "--bench"]).unwrap();
        assert_eq!(args.bench, Some(1000));
        assert!(Cli::try_parse_from(["ov", "example.org", "--tui", "--plain"]).is_err());
        assert_eq!(
            Cli::try_parse_from(["ov", "example.org", "--jump", "line:42"])
                .unwrap()
                .jump
                .as_deref(),
            Some("line:42")
        );
        assert_eq!(
            Cli::try_parse_from(["ov", "example.org", "--search", "needle"])
                .unwrap()
                .search
                .as_deref(),
            Some("needle")
        );
        assert!(
            Cli::try_parse_from(["ov", "example.org", "--jump", "42", "--search", "needle"])
                .is_err()
        );
        assert!(
            Cli::try_parse_from(["ov", "example.org", "--tree"])
                .unwrap()
                .tree
        );
        assert!(
            Cli::try_parse_from([
                "ov",
                "example.org",
                "--jump",
                "id:org:abc",
                "--zoom",
                "--print"
            ])
            .unwrap()
            .zoom
        );
        assert!(Cli::try_parse_from(["ov", "example.org", "--zoom"]).is_err());
        assert!(Cli::try_parse_from(["ov", "example.org", "--tree", "--tui"]).is_err());
        let fill = Cli::try_parse_from([
            "ov",
            "example.md",
            "--fill-column",
            "90",
            "--markdown-fill-column",
            "72",
        ])
        .unwrap();
        assert_eq!(
            (fill.fill_column, fill.markdown_fill_column),
            (Some(90), Some(72))
        );
        assert!(Cli::try_parse_from(["ov", "example.org", "--org-fill-column", "19"]).is_err());
    }

    #[test]
    fn relative_input_paths_become_absolute() {
        let cwd = std::env::current_dir().unwrap();
        let bare = resolve_input_path(Path::new("x.org"), None).unwrap();
        assert_eq!(bare, cwd.join("x.org"));
        assert_eq!(bare.parent(), Some(cwd.as_path()));
        let target = InitialTarget::Jump(JumpTarget::Id("org:lookup-target".into()));
        let found = resolve_input_path(Path::new("tests/fixtures/lookup"), Some(&target)).unwrap();
        assert!(found.is_absolute());
        assert!(found.ends_with("lookup/nested/match.org"));
    }

    #[test]
    fn directory_lookup_verifies_exact_id_and_rejects_duplicates() {
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        let target = InitialTarget::Jump(JumpTarget::Id("org:lookup-target".into()));
        let found = resolve_input_path(&fixtures.join("lookup"), Some(&target)).unwrap();
        assert!(found.ends_with("lookup/nested/match.org"));
        let archived = InitialTarget::Jump(JumpTarget::Id("org:archive-target".into()));
        let found = resolve_input_path(&fixtures.join("lookup"), Some(&archived)).unwrap();
        assert!(found.ends_with("lookup/nested/archive.org_archive"));
        assert_eq!(ViewKind::of(&found), ViewKind::Org);
        assert!(resolve_input_path(&fixtures.join("lookup"), None).is_err());
        let duplicate = InitialTarget::Jump(JumpTarget::Id("org:duplicate-target".into()));
        assert!(
            resolve_input_path(&fixtures.join("duplicates"), Some(&duplicate))
                .unwrap_err()
                .to_string()
                .contains("more than one file")
        );
    }

    #[test]
    fn directory_lookup_searches_hidden_ignored_and_uppercase_files() {
        let root = std::env::temp_dir().join(format!("ov-id-lookup-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join(".hidden")).unwrap();
        fs::write(root.join(".ignore"), "ignored.org\n").unwrap();
        let entry = |id: &str| format!("* Entry\n:PROPERTIES:\n:ID: {id}\n:END:\n");
        fs::write(root.join("ignored.org"), entry("org:ignored")).unwrap();
        fs::write(root.join(".hidden/note.org"), entry("org:hidden")).unwrap();
        let mut latin1 = entry("org:upper").into_bytes();
        latin1.extend_from_slice(b"caf\xe9\n");
        fs::write(root.join("NOTE.ORG"), latin1).unwrap();
        fs::write(root.join("a.org"), entry("org:twice")).unwrap();
        fs::write(root.join(".hidden/b.org"), entry("org:twice")).unwrap();
        let lookup = |id: &str| {
            resolve_input_path(&root, Some(&InitialTarget::Jump(JumpTarget::Id(id.into()))))
        };
        use std::os::unix::fs::PermissionsExt;
        fs::create_dir_all(root.join("locked")).unwrap();
        fs::set_permissions(root.join("locked"), fs::Permissions::from_mode(0o000)).unwrap();
        assert!(lookup("org:ignored").unwrap().ends_with("ignored.org"));
        fs::set_permissions(root.join("locked"), fs::Permissions::from_mode(0o755)).unwrap();
        assert!(lookup("org:hidden").unwrap().ends_with(".hidden/note.org"));
        assert!(lookup("org:upper").unwrap().ends_with("NOTE.ORG"));
        let duplicate = lookup("org:twice").unwrap_err().to_string();
        assert!(
            duplicate.contains("a.org") && duplicate.contains(".hidden/b.org"),
            "{duplicate}"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn hides_org_metadata_without_eating_source_block_text() {
        let source = "#+title: Hidden title\n* TODO C7 — A card\n:PROPERTIES:\n:ID: hidden-id\n:END:\n:LOGBOOK:\nCLOCK: [2026-09-25 Fri]\n:END:\n*Bold claim* and =inline code=.\n- [ ] Keep checklist\n[[file-rev:abc:~/src/x.org][linked note]]\n#+begin_src sh\n:PROPERTIES:\n#+title: literal code\n#+end_src\n* meta\n:PROPERTIES:\n:CARD_ID: C7\n:END:\nSecret bookkeeping\n";
        let preview = render(source, 76, false);
        assert!(preview.contains("TODO C7 — A card"));
        assert!(preview.contains("– [ ] Keep checklist"));
        assert!(preview.contains("Bold claim and inline code."));
        assert!(preview.contains("linked note"));
        assert!(!preview.contains("(<file-rev:abc:~/src/x.org>)"));
        assert!(preview.contains("│ :PROPERTIES:"));
        assert!(preview.contains("│ #+title: literal code"));
        assert!(!preview.contains("hidden-id"));
        assert!(!preview.contains("Secret bookkeeping"));
        assert!(!preview.contains("CLOCK:"));
        assert!(!preview.contains("Hidden title"));
    }

    #[test]
    fn hides_top_comment_meta_with_file_keywords() {
        let source = "* COMMENT meta\n:PROPERTIES:\n:CARD_ID: C7\n:END:\n#+title: Hidden title\n#+TODO: TODO STARTED WAITING | DONE\nSecret bookkeeping\n* TODO C7 — A card\nVisible body\n";
        let preview = render(source, 76, false);
        assert!(preview.contains("TODO C7 — A card"));
        assert!(preview.contains("Visible body"));
        assert!(!preview.contains("COMMENT meta"));
        assert!(!preview.contains("Secret bookkeeping"));
        assert!(!preview.contains("Hidden title"));
    }

    #[test]
    fn comment_heading_and_lines_use_muted_org_color() {
        let source = "* COMMENT buffer local variables\n# Local Variables:\n# org-babel-python-command: python3\n# End:\n";
        let preview = render_view(source, 80, true, &HashSet::new(), true).text;
        assert!(preview.contains("\x1b[38;2;96;101;111mCOMMENT"));
        assert!(preview.contains("\x1b[38;2;96;101;111m  # Local Variables:"));
        assert!(preview.contains("\x1b[38;2;96;101;111m  # End:"));
    }

    #[test]
    fn comment_subtree_is_hidden_until_drawers_are_shown() {
        let source =
            "* COMMENT private note\nSecret.\n** Child\nAlso secret.\n* Visible\nPublic.\n";
        let hidden = render(source, 80, false);
        assert!(!hidden.contains("private note"));
        assert!(!hidden.contains("Also secret"));
        assert!(hidden.contains("Visible"));
        let shown = render_view(source, 80, false, &HashSet::new(), true).text;
        assert!(shown.contains("COMMENT private note"));
        assert!(shown.contains("Also secret"));
    }

    #[test]
    fn document_without_explicit_title_uses_path_only_in_header() {
        let preview = render_document(
            "* COMMENT org config\n* Links\n",
            Path::new("/tmp/dentatle.org"),
            80,
            false,
        );
        assert!(preview.starts_with("/tmp/dentatle.org\n\n"));
        assert!(!preview.contains("COMMENT org config"));
        assert!(preview.contains("Links"));
    }

    #[test]
    fn indents_entry_bodies_at_their_outline_depth() {
        let source = "* Parent\nParent body with enough words to wrap on a narrow preview window.\n- [ ] Parent task with enough words to wrap.\n** Child\nChild body with enough words to wrap on a narrow preview window.\n#+begin_src sh\necho child\n#+end_src\n* Sibling\nSibling body.\n";
        let preview = render(source, 40, false);
        assert!(preview.contains("◉ Parent\n  Parent body"));
        assert!(preview.contains("  – [ ] Parent task"));
        assert!(preview.contains("*◈ Child\n   Child body"));
        assert!(preview.contains("   │ echo child"));
        assert!(preview.contains("◉ Sibling\n  Sibling body."));
    }

    #[test]
    fn colors_headings_states_and_link_labels_like_org_faces() {
        let source = "* TODO Open\n[[file:here.org][A link]]\n** DONE Closed\nBody.\n";
        let preview = render(source, 60, true);
        assert!(preview.contains("\x1b[1;38;2;81;175;239m⌖\x1b[0m"));
        assert!(preview.contains("\x1b[1;38;2;0;95;255mTODO"));
        assert!(preview.contains("\x1b[1;4;38;2;81;175;239mA link"));
        assert!(preview.contains(
            "\x1b[38;2;36;39;48m*\x1b[0m\x1b[38;2;197;123;219m✔\x1b[0m\x1b[38;2;153;153;153m "
        ));
        assert!(preview.contains("\x1b[1;38;2;34;139;34mDONE"));
    }

    #[test]
    fn colors_inline_org_emphasis_and_keeps_literal_source() {
        let source = "* Styled\n=code= ~verbatim~ *bold* /italic/ _under_ +strike+\n#+begin_src sh\nprintf '=literal= *literal*'\n#+end_src\n";
        let preview = render(source, 100, true);
        assert!(preview.contains("\x1b[38;2;123;194;117mcode\x1b[0m"));
        assert!(preview.contains("\x1b[38;2;255;211;155mverbatim\x1b[0m"));
        assert!(preview.contains("\x1b[1mbold\x1b[0m"));
        assert!(preview.contains("\x1b[3mitalic\x1b[0m"));
        assert!(preview.contains("\x1b[4munder\x1b[0m"));
        assert!(preview.contains("\x1b[9mstrike\x1b[0m"));
        assert!(preview.contains("=literal= *literal*"));
    }

    #[test]
    fn cli_header_uses_title_under_comment_meta_and_path() {
        let source = "* COMMENT meta\n#+title: Visible document title\n* Body\nDetails.\n";
        let preview = render_document(source, Path::new("/tmp/example.org"), 76, false);
        assert!(preview.starts_with("Visible document title\n/tmp/example.org\n\n"));
        assert!(!preview.contains("COMMENT meta"));
    }

    #[test]
    fn display_paths_replace_terminal_controls_in_file_names() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root =
            std::env::temp_dir().join(format!("c-org-evil-name-{}-{nonce}", std::process::id()));
        fs::create_dir_all(root.join(".git")).unwrap();
        let evil = root.join("evil\x1b]2;PWNED\x07\r\u{009b}.org");
        fs::write(&evil, "* Heading\n").unwrap();
        assert_eq!(display_path(&evil), "evil?]2;PWNED???.org");
        let home_label = display_home_path(&evil);
        assert!(home_label.ends_with("evil?]2;PWNED???.org"));
        let printed = render_document("* Heading\n", &evil, 80, true);
        assert!(!printed.contains(['\x07', '\r', '\u{009b}']));
        assert!(!printed.contains("\x1b]"));
        let plain = render_document("* Heading\n", &evil, 80, false);
        assert!(plain.contains("evil?]2;PWNED???.org"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn header_paths_are_project_relative_and_outside_paths_use_home() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root =
            std::env::temp_dir().join(format!("c-org-path-test-{}-{nonce}", std::process::id()));
        let card = root.join("notes/card.org");
        fs::create_dir_all(root.join(".git")).unwrap();
        fs::create_dir_all(card.parent().unwrap()).unwrap();
        fs::write(&card, "* Card\n").unwrap();
        assert_eq!(display_path(&card), "notes/card.org");
        fs::remove_dir_all(root).unwrap();
        if let Some(home) = std::env::var_os("HOME") {
            let outside = Path::new(&home).join("not-a-project/case.org");
            assert_eq!(display_path(&outside), "~/not-a-project/case.org");
            assert_eq!(display_home_path(&outside), "~/not-a-project/case.org");
            assert_eq!(display_home_path(Path::new(&home)), "~");
        }
        assert_eq!(
            display_home_path(Path::new("relative/card.org")),
            "relative/card.org"
        );
        assert_eq!(
            display_home_path(Path::new("/tmp/card.org")),
            "/tmp/card.org"
        );
    }

    #[test]
    fn link_descriptions_render_inline_markup_before_link_color() {
        let source = "* Test\n[[file:x][=Readout::decode=]]\n";
        let preview = render(source, 80, true);
        assert!(preview.contains("\x1b[1;4;38;2;81;175;239mReadout::decode\x1b[0m"));
        assert!(!preview.contains("=Readout::decode="));
    }

    #[test]
    fn folding_hides_only_the_selected_outline_subtree() {
        let source = "* First\nFirst body.\n** Child\nChild body.\n* Second\nSecond body.\n";
        let folded = HashSet::from([0]);
        let view = render_view(source, 76, false, &folded, false);
        assert!(view.text.contains("◉ First ⤷"));
        assert!(!view.text.contains("First body."));
        assert!(!view.text.contains("Child body."));
        assert!(view.text.contains("◉ Second"));
        assert_eq!(view.headings.len(), 2);
        assert_eq!(view.headings[0].offset, 0);
        assert_eq!(view.headings[1].title, "Second");
    }

    #[test]
    fn interactive_rows_keep_source_lines_through_wrapping_and_hidden_metadata() {
        let source = "* Parent\n#+title: hidden\nA long line with enough words to wrap across several display rows.\n** Child\nBody.\n\n";
        let view = render_view(source, 24, false, &HashSet::new(), false);
        let rows: Vec<_> = view.text.lines().collect();
        assert_eq!(view.source_lines.len(), rows.len());
        let child = view
            .headings
            .iter()
            .find(|heading| heading.title == "Child")
            .unwrap();
        assert_eq!(view.source_lines[child.row], Some(4));
        let wrapped = view
            .source_lines
            .iter()
            .filter(|line| **line == Some(3))
            .count();
        assert!(wrapped > 1);
        assert!(!view.source_lines.contains(&Some(2)));
    }

    #[test]
    fn org_paragraphs_reflow_independently_of_source_line_breaks() {
        let broken = "* Note\nA paragraph starts\nwith these words and continues across a source line boundary before it ends.\n";
        let joined = "* Note\nA paragraph starts with these words and continues across a source line boundary before it ends.\n";
        let layout = ParagraphLayout {
            fill_column: 42,
            markdown: false,
        };
        let render =
            |source| render_view_with_layout(source, 120, false, &HashSet::new(), false, layout);
        let broken = render(broken);
        let joined = render(joined);
        assert_eq!(broken.text, joined.text);
        assert_eq!(broken.row_for_line(2), broken.row_for_line(3));
        assert!(broken.row_for_line(3).is_some());
        assert!(broken
            .text
            .lines()
            .skip(1)
            .all(|line| super::visible_width(line) <= 42));
    }

    #[test]
    fn markdown_soft_breaks_reflow_but_hard_breaks_remain() {
        use crate::document::{OutlineDocument, ViewKind};
        let layout = ParagraphLayout {
            fill_column: 36,
            markdown: true,
        };
        let soft_source = OutlineDocument::from_source(
            ViewKind::Markdown,
            "# Note\nFirst line with words\ncontinued on the next line.\n",
            Path::new("note.md"),
        );
        let soft =
            render_view_with_layout(&soft_source, 100, false, &HashSet::new(), false, layout);
        assert!(soft.text.contains("First line with words continued"));
        let hard_source = OutlineDocument::from_source(
            ViewKind::Markdown,
            "# Note\nFirst line with words  \ncontinued on the next line.\n",
            Path::new("note.md"),
        );
        let hard =
            render_view_with_layout(&hard_source, 100, false, &HashSet::new(), false, layout);
        assert!(hard.text.contains("First line with words\n"));
        assert!(hard.text.contains("continued on the next line."));
    }

    #[test]
    fn markdown_list_items_reflow_across_source_line_breaks() {
        use crate::document::{OutlineDocument, ViewKind};
        let layout = ParagraphLayout {
            fill_column: 48,
            markdown: true,
        };
        let broken = "# Note\n- QEC: complete flattened memory DEM, 120 detectors, 1953 error\n  instructions, 502 native matching edges. Noise 0.001 at four circuit\nsites recorded by the module spike.\n- Recovery: actual counted repair contract.\n";
        let joined = "# Note\n- QEC: complete flattened memory DEM, 120 detectors, 1953 error instructions, 502 native matching edges. Noise 0.001 at four circuit sites recorded by the module spike.\n- Recovery: actual counted repair contract.\n";
        let render = |text| {
            let document =
                OutlineDocument::from_source(ViewKind::Markdown, text, Path::new("note.md"));
            render_view_with_layout(&document, 100, false, &HashSet::new(), false, layout)
        };
        let broken = render(broken);
        let joined = render(joined);
        assert_eq!(broken.text, joined.text);
        assert!(broken.row_for_line(4).is_some());
        assert!(broken
            .text
            .lines()
            .all(|line| super::visible_width(line) <= 48));
        assert!(broken.text.contains("\n    "));
    }

    #[test]
    fn reflow_carries_inline_face_across_rows() {
        let rows = super::wrap_line("\x1b[31mone two three four\x1b[0m", 9, false);
        assert!(rows.len() > 1);
        assert!(rows[0].ends_with("\x1b[0m"));
        assert!(rows[1].starts_with("\x1b[31m"));
    }

    #[test]
    fn babel_blocks_have_a_frame_highlighting_and_correct_source_rows() {
        let source = "* Example\n#+begin_src sh\necho 'hello' && true\n#+end_src\n";
        let view = render_view(source, 40, true, &HashSet::new(), false);
        assert!(view.text.contains("╭─ sh "));
        assert!(view.text.contains("╰────"));
        assert!(view.text.contains("echo"));
        assert!(view.text.contains("\x1b[38;2;"));
        assert!(view.source_lines.contains(&Some(3)));
        assert_eq!(view.source_lines.len(), view.text.lines().count());
    }

    #[test]
    fn source_blocks_use_the_available_width_and_mark_actual_wraps() {
        let long = "abcdefghijklmnopqrstuvwxyz".repeat(4);
        let source = format!("* Example\n#+begin_src sh\necho {long}\n#+end_src\n");
        let wide = render_view(&source, 160, false, &HashSet::new(), false);
        assert_eq!(
            wide.source_lines
                .iter()
                .filter(|line| **line == Some(3))
                .count(),
            1
        );
        assert!(!wide.text.contains('↳'));
        assert!(wide.text.lines().all(|line| visible_width(line) <= 160));

        let narrow = render_view(&source, 50, false, &HashSet::new(), false);
        assert!(
            narrow
                .source_lines
                .iter()
                .filter(|line| **line == Some(3))
                .count()
                > 1
        );
        assert!(narrow.text.contains("│ ↳ "));
        assert!(narrow.text.lines().all(|line| visible_width(line) <= 50));
    }

    #[test]
    fn results_other_blocks_and_timestamps_keep_org_faces_and_source_rows() {
        let source = "* Example\n<2026-09-25 Fri> [2026-09-25 Fri]\n#+RESULTS:\n: value\n#+begin_example\n| literal | table |\n#+end_example\n#+begin_quote\nquoted text\n#+end_quote\n#+begin_export html\n<b>html</b>\n#+end_export\n";
        let view = render_view(source, 80, true, &HashSet::new(), false);
        assert!(view.text.contains("\x1b[38;2;30;144;255m<2026-09-25 Fri>"));
        assert!(view.text.contains("\x1b[38;2;30;144;255m[2026-09-25 Fri]"));
        assert!(view.text.contains("\x1b[38;2;126;126;135m  #+RESULTS:"));
        assert!(view.text.contains("\x1b[38;2;255;211;155m  : value"));
        assert!(view.text.contains("╭─ example "));
        assert!(view.text.contains("╭─ quote "));
        assert!(view.text.contains("╭─ html "));
        assert!(view.text.contains("| literal | table |"));
        assert_eq!(view.source_lines.len(), view.text.lines().count());
        assert!(view.source_lines.contains(&Some(6)));
        assert!(view.source_lines.contains(&Some(11)));
    }

    #[test]
    fn latex_fragments_and_environments_keep_source_positions() {
        let source = "* Math\nInline $x^2+y^2=z^2$ and \\(a+b\\).\n\\begin{align}\na &= b + c \\\\\n\\end{align}\n";
        let view = render_view(source, 80, true, &HashSet::new(), false);
        assert!(view.text.contains("\x1b[38;2;188;143;203mx²+y²=z²"));
        assert!(view.text.contains("\x1b[38;2;188;143;203ma+b"));
        assert!(view.text.contains("\x1b[38;2;188;143;203m  ╭─ align"));
        assert_eq!(view.source_lines.len(), view.text.lines().count());
        assert!(view.source_lines.contains(&Some(4)));
    }

    #[test]
    fn dollar_math_renders_even_when_org_parser_only_finds_nested_commands() {
        let source = "* Math\n$x\\in\\mathbb{R}$ and ~ $literal$ ~\n";
        let view = render_view(source, 80, false, &HashSet::new(), false);
        assert!(view.text.contains("x∈ℝ"));
    }

    #[test]
    fn dollar_math_follows_org_border_rules() {
        let source = "* Shell\nSet $HOME/$USER paths. Costs $5-$10 today.\nEnergy is $E=mc^2$. Sum $a+b$, done.\n| $5-$10 | $x^2$ |\n";
        let plain = render(source, 100, false);
        assert!(
            plain.contains("Set $HOME/$USER paths. Costs $5-$10 today."),
            "{plain}"
        );
        assert!(plain.contains("Energy is E=mc². Sum a+b, done."), "{plain}");
        assert!(plain.contains("│ $5-$10 │ x²"), "{plain}");
    }

    #[test]
    fn table_rules_render_as_rules_for_org_and_markdown() {
        let org = render("* T\n| a | 1 |\n|---|---|\n| - | -- |\n", 80, false);
        let rows: Vec<_> = org.lines().skip(1).map(str::trim).collect();
        assert_eq!(rows, ["│ a │  1 │", "├───┼────┤", "│ - │ -- │"], "{org}");
        let markdown = ViewKind::Markdown.prepare("| Name | Value |\n| :--- | ---: |\n| a | 1 |\n");
        let plain = render_view_with_layout(
            &markdown,
            80,
            false,
            &HashSet::new(),
            false,
            ParagraphLayout {
                fill_column: 80,
                markdown: true,
            },
        )
        .text;
        let rows: Vec<_> = plain.lines().map(str::trim).collect();
        assert_eq!(
            rows,
            ["│ Name │ Value │", "├──────┼───────┤", "│ a    │     1 │"],
            "{plain}"
        );
    }

    #[test]
    fn org_table_columns_align_across_header_separator_and_numbers() {
        let source = "* Results\n| Cohort | Ratio | Interval |\n|--------+-------+----------|\n| sparse | 0.953 | [0.9, 1] |\n| mutual | 1.007 | [0.99, 1.02] |\n";
        let preview = render(source, 100, false);
        let rows: Vec<_> = preview
            .lines()
            .filter(|line| line.contains('│') || line.contains('┼'))
            .collect();
        assert_eq!(rows.len(), 4);
        let separators: Vec<Vec<_>> = rows
            .iter()
            .map(|row| {
                row.chars()
                    .enumerate()
                    .filter_map(|(col, ch)| matches!(ch, '│' | '┼' | '├' | '┤').then_some(col))
                    .collect()
            })
            .collect();
        assert!(separators.windows(2).all(|pair| pair[0] == pair[1]));
    }

    #[test]
    fn org_table_cells_render_links_and_wrap_the_labels() {
        let source = "* Routes\n| Result | Required route |\n|--------+----------------|\n| Cubic | See [[#sec:proof][the proof section]] before applying the bound. |\n";
        let view = render_view(source, 54, true, &HashSet::new(), false);
        assert!(view.text.contains("\x1b[1;4;38;2;81;175;239mthe"));
        assert!(!view.text.contains("[[#sec:proof]"));
        assert!(view.text.lines().all(|line| visible_width(line) <= 54));
    }

    #[test]
    fn org_links_render_inside_each_block_kind() {
        for kind in ["center", "quote", "verse", "example", "src"] {
            let open = if kind == "src" {
                "#+begin_src text".to_owned()
            } else {
                format!("#+begin_{kind}")
            };
            let source = format!("* Blocks\n{open}\nSee [[#proof][the proof]].\n#+end_{kind}\n");
            let view = render_view(&source, 80, true, &HashSet::new(), false);
            assert!(
                view.text.contains("\x1b[1;4;38;2;81;175;239mthe proof"),
                "{kind}"
            );
            assert!(!view.text.contains("[[#proof]"), "{kind}");
        }
    }

    #[test]
    fn center_block_uses_normal_org_layout_and_centers_its_table() {
        let source = "* Results\n#+begin_center\nA centered sentence.\n| Result | Route |\n|--------+-------|\n| Cubic | [[#proof][Proof]] |\n#+end_center\nAfterwards.\n";
        let view = render_view(source, 160, true, &HashSet::new(), false);
        assert!(!view.text.contains("╭─ center"));
        assert!(!view.text.contains("#+begin_center"));
        let sentence = view
            .text
            .lines()
            .find(|line| line.contains("centered sentence"))
            .unwrap();
        assert!(sentence.starts_with(&" ".repeat(30)));
        let table = view
            .text
            .lines()
            .find(|line| line.contains("Cubic"))
            .unwrap();
        assert!(table.starts_with(&" ".repeat(16)));
        assert_eq!(visible_width(table), 144);
        assert!(table.contains('│'));
        assert!(!table.contains("| Cubic"));
        assert!(table.contains("\x1b[1;4;38;2;81;175;239mProof"));
        assert!(view.text.contains("Afterwards."));
    }

    #[test]
    fn declared_markdown_block_highlights_nested_rust_fence() {
        let source = "* Notes\n#+begin_ai markdown\nA Markdown paragraph.\n```rust\nfn example() { let value = 1; }\n```\n#+end_ai\n";
        let view = render_view(source, 90, true, &HashSet::new(), false);
        assert!(view.text.contains("╭─ ai markdown "));
        let rust_line = view
            .text
            .lines()
            .find(|line| line.contains("example"))
            .unwrap();
        assert!(rust_line.contains("\x1b[38;2;"));
        assert!(rust_line.contains("fn"));
    }

    #[test]
    fn custom_emamux_babel_languages_use_their_source_syntax() {
        assert_eq!(super::syntax_extension("emamux"), "py");
        assert_eq!(super::syntax_extension("emamux-py"), "py");
        assert_eq!(super::syntax_extension("emamux-sh"), "sh");
        assert_eq!(super::syntax_extension("emamux-sql"), "sql");
    }

    #[test]
    fn bracketed_pandoc_link_labels_keep_the_final_bracket() {
        let source = "* Proof\nSee [[#eq:sample][[eq:sample]]].\n";
        let view = render_view(source, 80, false, &HashSet::new(), false);
        assert!(view.text.contains("[eq:sample]"));
        assert!(!view.text.contains("(<#eq:sample>)"));
        assert!(!view.text.contains("[[#eq:sample]"));
    }

    #[test]
    fn undescribed_custom_id_links_use_the_heading_title() {
        let source = "* Numerical obstruction\n:PROPERTIES:\n:CUSTOM_ID: part:numerical\n:END:\nSee [[#part:numerical][]].\n";
        let view = render_view(source, 90, true, &HashSet::new(), false);
        assert!(view
            .text
            .contains("\x1b[1;4;38;2;81;175;239mNumerical obstruction"));
        assert!(!view.text.contains("#part:numerical"));
    }

    #[test]
    fn named_targets_and_equation_labels_are_hidden_in_pretty_view() {
        let source = "* Proof\n<<eq:sample>>\nThe equation \\[x=1.\\label{eq:other}\\] follows.\n";
        let view = render_view(source, 90, false, &HashSet::new(), false);
        assert!(!view.text.contains("<<eq:sample>>"));
        assert!(!view.text.contains("<<eq:other>>"));
        assert!(!view.text.contains("\\label"));
        assert!(view.text.contains("The equation"));
    }

    #[test]
    fn multiline_display_math_renders_whole_on_its_own_row() {
        let source = "* Math\nHere \\[\\mathcal{U}(A)=\\mathcal D_{\\mathrm{proj}}(C),\n \\qquad \\mathbb{P}^1\\subseteq C.\\] Done.\n";
        let view = render_view(source, 90, true, &HashSet::new(), false);
        assert!(!view.text.contains("\\["));
        assert!(!view.text.contains("\\]"));
        assert!(view.text.contains("𝒰"));
        assert!(view.text.contains("ℙ¹"));
        assert!(view.text.contains("Done."));
    }

    #[test]
    fn wide_table_wraps_cells_with_a_continuation_sigil_and_keeps_source_lines() {
        let source = "* Risk\n| Risk | Disposition |\n|------+-------------|\n| Browser smoke accepts an old package merely because its JS file exists | Require fresh smoke on each platform. |\n";
        let view = render_view(source, 60, false, &HashSet::new(), false);
        let table_rows: Vec<_> = view
            .text
            .lines()
            .filter(|line| line.contains('│'))
            .collect();
        assert!(table_rows.len() > 3);
        assert!(table_rows.iter().any(|line| line.contains("↳ │")));
        assert!(table_rows.iter().all(|line| visible_width(line) <= 60));
        assert!(
            view.source_lines
                .iter()
                .filter(|line| **line == Some(4))
                .count()
                > 1
        );
    }

    #[test]
    fn wrapped_table_preserves_inline_emphasis_on_continuation_rows() {
        let source = "* Notes\n| First | Second |\n|-------+--------|\n| A very long *bold phrase across a wrapped cell* | =code= stays styled |\n";
        let view = render_view(source, 42, true, &HashSet::new(), false);
        assert!(view.text.contains("\x1b[1m"));
        assert!(view.text.contains("\x1b[38;2;123;194;117mcode"));
        assert!(view.text.lines().any(|line| line.contains("↳")));
        assert!(view.text.lines().all(|line| visible_width(line) <= 42));
    }

    #[test]
    fn short_org_table_rule_aligns_with_the_whole_table() {
        let source = "* Results\n| Path | Median | Samples | Scope |\n|-\n| Rust CLI | 0.86 ms | 50 | launch, parse, render |\n";
        let output = render(source, 80, false);
        let rows: Vec<_> = output
            .lines()
            .filter(|line| line.contains('│') || line.contains('├'))
            .collect();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].find('│'), rows[1].find('├'));
        assert_eq!(visible_width(rows[0]), visible_width(rows[1]));
        assert_eq!(visible_width(rows[1]), visible_width(rows[2]));
    }

    #[test]
    fn adjacent_dynamic_org_tables_have_one_blank_display_row() {
        let source = "* Reports\n| First | Value |\n| A | 1 |\n#+END:\n#+BEGIN: org-ql\n| Second | Value |\n| B | 2 |\n";
        let output = render(source, 80, false);
        let first = output
            .lines()
            .position(|line| line.contains(" A "))
            .unwrap();
        let second = output
            .lines()
            .position(|line| line.contains(" Second "))
            .unwrap();
        assert_eq!(second, first + 2);
    }

    #[test]
    fn drawers_reveal_comment_meta() {
        let source = "* COMMENT meta\n:PROPERTIES:\n:SECRET: hidden\n:END:\n* Card\n:PROPERTIES:\n:ID: visible-on-demand\n:END:\nBody\n";
        let normal = render_view(source, 80, false, &HashSet::new(), false).text;
        let shown = render_view(source, 80, false, &HashSet::new(), true).text;
        assert!(!normal.contains("visible-on-demand"));
        assert!(shown.contains("visible-on-demand"));
        assert!(!normal.contains("hidden"));
        assert!(shown.contains("hidden"));
    }

    #[test]
    fn shown_drawers_use_org_faces_for_delimiters_keys_values_and_dates() {
        let source = "* Card\n:PROPERTIES:\n:ID:       org:abc\n:ADDED:    [2026-09-25 Fri 13:57]\n:END:\n:LOGBOOK:\n- State \"DONE\" from [2019-12-17 Tue 15:06]\nCLOCK: [2026-09-25 Fri 13:57]\n:END:\n";
        let shown = render_view(source, 80, true, &HashSet::new(), true).text;
        assert!(shown.contains("\x1b[38;2;98;104;110m:PROPERTIES:\x1b[0m"));
        assert!(shown.contains("\x1b[38;2;85;85;85m:ID:\x1b[0m"));
        assert!(shown.contains("\x1b[38;2;126;126;135m       org:abc"));
        assert!(shown.contains("\x1b[38;2;30;144;255m[2026-09-25 Fri 13:57]"));
        assert!(shown.contains("\x1b[38;2;98;104;110m:END:\x1b[0m"));
        assert!(shown.contains("\x1b[38;2;177;180;183m- State \"DONE\" from "));
        assert!(shown.contains("\x1b[38;2;177;180;183mCLOCK:\x1b[0m"));
        let plain = render_view(source, 80, false, &HashSet::new(), true).text;
        assert!(!plain.contains("\x1b["));
    }

    #[test]
    fn org_link_targets_are_colored_in_text_and_literal_blocks() {
        let source = "* Notes\nJump to <<anchor>>.\n#+begin_src sh\necho yes # (ref:sample_day)\n#+end_src\n";
        let shown = render_view(source, 100, true, &HashSet::new(), false).text;
        assert!(shown.contains("\x1b[1;38;2;198;164;108m🏳\x1b[0m"));
        assert!(shown.contains("\x1b[38;2;198;164;108m(ref:sample_day)"));
        let plain = render_view(source, 100, false, &HashSet::new(), false).text;
        assert!(!plain.contains("\x1b["));
    }

    #[test]
    fn stray_math_delimiters_do_not_swallow_later_paragraphs() {
        let source = "* Regex\nUse =foo\\(= in regex.\n\nThis paragraph keeps its spaces.\n* Next\nOpen \\[ never closed.\n\nStill has spaces here.\n";
        let plain = render(source, 80, false);
        assert!(plain.contains("Use foo\\( in regex."), "{plain}");
        assert!(
            plain.contains("This paragraph keeps its spaces."),
            "{plain}"
        );
        assert!(plain.contains("Open \\[ never closed."), "{plain}");
        assert!(plain.contains("Still has spaces here."), "{plain}");
        let markdown =
            ViewKind::Markdown.prepare("Index foo\\[0] here.\n\nNext paragraph keeps spaces.\n");
        let plain = render_view_with_layout(
            &markdown,
            80,
            false,
            &HashSet::new(),
            false,
            ParagraphLayout {
                fill_column: 80,
                markdown: true,
            },
        )
        .text;
        assert!(plain.contains("Next paragraph keeps spaces."), "{plain}");
    }

    #[test]
    fn markdown_fenced_org_and_prose_keywords_render_literally() {
        let markdown =
            ViewKind::Markdown.prepare("# Doc\n```org\n* fake\n#+end_src\n```\n#+TITLE stays\n");
        let view = render_view_with_layout(
            &markdown,
            60,
            false,
            &HashSet::new(),
            false,
            ParagraphLayout {
                fill_column: 60,
                markdown: true,
            },
        );
        let rows: Vec<_> = view.text.lines().map(str::trim).collect();
        assert!(
            rows.iter().any(|row| row.starts_with("│ * fake ")),
            "{rows:?}"
        );
        assert!(
            rows.iter().any(|row| row.starts_with("│ #+end_src ")),
            "{rows:?}"
        );
        assert!(rows.contains(&"#+TITLE stays"), "{rows:?}");
        assert!(!view.text.contains('\u{200B}'));
        assert_eq!(view.headings.len(), 1);
    }

    #[test]
    fn text_after_multiline_math_stays_paragraph_text() {
        for (tail, shown) in [
            ("- not a list item.", "- not a list item."),
            ("| x |", "| x |"),
            ("* x", "* x"),
            ("#+not a keyword", "#+not a keyword"),
        ] {
            let source = format!("* T\nText \\(a +\nb\\) {tail}\n");
            let plain = render(&source, 80, false);
            let rows: Vec<_> = plain.lines().map(str::trim).collect();
            assert_eq!(
                rows,
                ["◉ T", format!("Text a+b {shown}").as_str()],
                "{plain}"
            );
        }
    }

    #[test]
    fn escaped_markdown_code_lines_get_no_bullets() {
        // Indented code inside a list item cannot become a block, so its
        // lines are escaped instead; they must stay literal.
        let markdown = ViewKind::Markdown.prepare("- item\n\n      * x\n      - y\n");
        let plain = render_view_with_layout(
            &markdown,
            80,
            false,
            &HashSet::new(),
            false,
            ParagraphLayout {
                fill_column: 80,
                markdown: true,
            },
        )
        .text;
        assert!(plain.contains("* x"), "{plain}");
        assert!(plain.contains("- y"), "{plain}");
        assert!(!plain.contains("• x") && !plain.contains("– y"), "{plain}");
    }

    #[test]
    fn display_math_over_several_lines_is_converted_whole() {
        let source = "* Math\nThe energy is\n\\[\nE = mc^2 + \\frac{a}{\n b}\n\\]\nwhere m is mass and \\(x +\ny\\) inline.\n";
        let view = render_view(source, 80, false, &HashSet::new(), false);
        let rows: Vec<_> = view.text.lines().map(str::trim).collect();
        assert_eq!(
            rows,
            [
                "◉ Math",
                "The energy is",
                "E=mc²+a⁄b",
                "where m is mass and x+y inline."
            ]
        );
        assert_eq!(view.source_first_lines[2], Some(3));
        assert_eq!(view.source_first_lines[3], Some(7));
    }

    #[test]
    fn nested_math_brackets_are_not_org_links() {
        let source = "* Lemma\n\\(R_{Z,\\mathrm{src}}^{\\mathrm{red}}\n=\\mathbf C[[X_d,\\sigma']]_{\\mathrm{gr}}[\\sigma^0]\\) is the ring.\nSee [[#proof][the proof]].\n";
        let shown = render_view(source, 100, true, &HashSet::new(), false).text;
        assert!(!shown.contains("\x1b[1;4;38;2;81;175;239mX_d"));
        assert!(shown.contains("\x1b[1;4;38;2;81;175;239mthe proof"));
    }

    #[test]
    fn property_drawer_link_uses_normal_link_face_and_description() {
        let source = "* Root\n:PROPERTIES:\n:ORIGINAL: [[id:org:sample][Sample]]\n:END:\n";
        let shown = render_view(source, 100, true, &HashSet::new(), true).text;
        assert!(shown.contains("\x1b[1;4;38;2;81;175;239mSample\x1b[0m"));
        assert!(!shown.contains("(<id:org:sample>)"));
        let hidden = render_view(source, 100, true, &HashSet::new(), false).text;
        assert!(!hidden.contains("Sample"));
    }
}
