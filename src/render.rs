//! The Org and Markdown renderer: parses a document, lays it out at a
//! width and returns styled rows with their source-line mapping. Both the
//! `--print` preview and the interactive viewer call it; it knows nothing
//! about terminals, input or the event loop.

mod backlinks;
mod code;
pub(crate) mod conversion;
mod fused;
pub(crate) mod provenance;
#[cfg(test)]
mod recipe_queries;
mod table;

pub(crate) use backlinks::backlinks;
use code::CodeBlock;
pub(crate) use code::{install_worker_panic_hook, is_expected_worker_panic, CodeHighlightCache};
pub(crate) use fused::Unsupported;
use table::table_layouts;

use crate::document::{LiteralKind, LiteralSpan, LiteralView};
use crate::folds::{Fold, Folds};
use crate::latex;
/// Displayed action geometry, prepared alongside appearance and reused by
/// hover and linked selection without interpreting text during painting.
#[derive(Clone, Copy)]
pub(crate) struct RowAction {
    pub(crate) start: usize,
    pub(crate) end: usize,
    pub(crate) id: crate::document::actions::ActionId,
    pub(crate) hover: bool,
}

use crate::mode::{KeywordFaces, MajorMode, RowFace};
use crate::paths::display_path;
use crate::tui::faces::{self, FaceId};
use orgize::{
    ast::{Clock, Drawer, Entity, Headline, Keyword, PropertyDrawer},
    config::UseSubSuperscript,
    rowan::ast::AstNode,
    ParseConfig, SyntaxKind,
};
use std::borrow::Cow;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, OnceLock};
use std::{
    collections::HashMap,
    hash::{BuildHasherDefault, DefaultHasher},
    path::Path,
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

/// A document or source outline entry needed to draw its tree row.
#[derive(Clone, Copy)]
pub(crate) struct OutlineRow<'a> {
    pub(crate) offset: usize,
    pub(crate) level: usize,
    pub(crate) id: Option<&'a str>,
    /// The part of the heading line the row leaves out, from and to bytes
    /// after `offset`: the title after its main part
    /// ([`crate::document::structure::Heading::title_cut`]).
    pub(crate) title_cut: Option<(usize, usize)>,
}

/// Formatted tree rows and the source facts used by the companion controller.
pub(crate) struct OutlineRows {
    pub(crate) lines: Vec<String>,
    pub(crate) offsets: Vec<usize>,
    pub(crate) levels: Vec<usize>,
}

/// Render outline labels through the ordinary renderer so tree rows retain
/// the document's TODO keywords, literal spans, wrapping and decorations.
#[allow(clippy::too_many_arguments)] // Each argument is an explicit formatting input.
pub(crate) fn outline_rows<'a>(
    source: &str,
    literals: LiteralView<'_>,
    todo: &TodoKeywords,
    rows: impl Iterator<Item = OutlineRow<'a>> + Clone,
    render_columns: usize,
    show_ids: bool,
    decorations: Decorations,
    keyword_markers: KeywordMarkers,
    id_ansi: Option<&str>,
) -> OutlineRows {
    let mut headings_only = String::new();
    let mut heading_literals = Vec::new();
    for row in rows.clone() {
        let end = source[row.offset..]
            .find('\n')
            .map_or(source.len(), |length| row.offset + length);
        let shift = headings_only.len();
        // Without a cut, the empty cut at the line end keeps every span.
        let (cut_start, cut_end) = row.title_cut.map_or((end, end), |(from, to)| {
            (row.offset + from, row.offset + to)
        });
        heading_literals.extend(
            literals
                .within(row.offset..end)
                .filter(|span| span.end <= cut_start || span.start >= cut_end)
                .map(|span| {
                    let removed = if span.start >= cut_end && cut_end > cut_start {
                        cut_end - cut_start
                    } else {
                        0
                    };
                    LiteralSpan {
                        start: span.start - row.offset + shift - removed,
                        end: span.end - row.offset + shift - removed,
                        kind: span.kind,
                    }
                }),
        );
        headings_only.push_str(&source[row.offset..cut_start]);
        headings_only.push_str(&source[cut_end..end]);
        headings_only.push('\n');
    }
    let heading_literals = crate::document::Literals::new(heading_literals);
    let layout = ParagraphLayout::for_tree(decorations).with_keyword_markers(keyword_markers);
    let rendered = render_view_with_source_highlighting(
        &headings_only,
        render_columns,
        true,
        &Folds::new(),
        true,
        true,
        layout,
        heading_literals.view(0..headings_only.len()),
        Some(todo),
    );
    let rendered_lines: Vec<_> = rendered.text.lines().collect();
    let capacity = rows.size_hint().1.unwrap_or_else(|| rows.size_hint().0);
    let mut result = OutlineRows {
        lines: Vec::with_capacity(capacity),
        offsets: Vec::with_capacity(capacity),
        levels: Vec::with_capacity(capacity),
    };
    for (row, heading) in rows.zip(rendered.headings.iter()) {
        if let Some(line) = rendered_lines.get(heading.row) {
            let mut line = (*line).to_owned();
            if let Some(id) = row.id.filter(|_| show_ids) {
                line.push_str("  ");
                if let Some(style) = id_ansi {
                    line.push_str(style);
                }
                line.push('[');
                line.push_str(id);
                line.push(']');
                if id_ansi.is_some() {
                    line.push_str("\x1b[0m");
                }
            }
            result.lines.push(line);
            result.offsets.push(row.offset);
            result.levels.push(row.level);
        }
    }
    result
}

/// The width Org and Markdown rows lay out to in a window: one column is
/// left for the cursor and scroll mark, and the renderer's minimum is one
/// below the window floor so text wraps instead of being clipped.
pub(crate) const MIN_WINDOW_COLUMNS_FLOOR: usize = 4;

pub(crate) fn render_width(columns: usize) -> usize {
    columns.saturating_sub(1).max(MIN_WINDOW_COLUMNS_FLOOR - 1)
}

/// Structure of an Org document as parsed by orgize, in source byte offsets.
/// The renderer, outline and link scanners read these instead of rescanning
/// the raw text, so they agree on what is a heading, block or math.
#[derive(Default)]
pub(crate) struct OrgStructure {
    /// Merged ranges that are not drawn: meta and folded subtrees, drawers,
    /// clocks and keywords.
    pub(crate) excluded: Vec<Range>,
    pub(crate) headings: HeadingArena,
    /// Offsets of the headings the outline drops (`* meta`, `COMMENT`),
    /// sorted, so a property drawer resolves to its own heading.
    #[cfg(test)]
    pub(crate) hidden_headings: Vec<usize>,
    /// Source ranges of top-level `meta` and `COMMENT` subtrees hidden with
    /// drawers, kept separate from folds and other excluded text.
    pub(crate) hidden_metadata: Vec<Range>,
    /// Single-line inline objects, sorted by start then by descending end.
    pub(crate) inline: Vec<InlineSpan>,
    pub(crate) drawers: Vec<DrawerRange>,
    /// The first-line offsets of the folded list items, blocks and drawers
    /// that hide text, sorted: each draws its fold's mark after its first
    /// line.
    folded_lines: Vec<usize>,
    latex_environments: Vec<Range>,
    /// Blocks drawn as a box, from `#+begin_` to `#+end_`, that are not
    /// inside another such block. A `#+begin_` line without its end line
    /// before the next heading is not a block, as in Org.
    blocks: Vec<BlockRange>,
    /// `#+begin_center` blocks, whose contents render as centered text.
    centers: Vec<BlockRange>,
    /// LaTeX fragments that span lines, such as `\[ ... \]` over several
    /// lines. Bounded by their paragraph, so a stray delimiter cannot run on.
    pub(crate) display_math: Vec<Range>,
    /// Parsed bracket links whose descriptions cross source lines.
    multiline_links: Vec<Range>,
    /// The glyph each Org entity in `inline` shows, by its start offset.
    entities: Vec<(usize, Box<str>)>,
    /// The fences of each Markdown code span piece in `inline` that has
    /// one: its start offset and the lengths of its opening and closing
    /// fences (`LiteralKind::Code`).
    code_fences: Vec<CodeFences>,
}

/// A Markdown code span piece's start offset and the byte lengths of its
/// opening and closing backtick fences.
type CodeFences = (usize, u16, u16);

/// Which inline markup rules a document renders under. Org follows the
/// user's Emacs settings (README lists the rules); Markdown converted to
/// Org keeps its italics. Both show or hide emphasis markers as the theme's
/// `hide-emphasis-markers` says.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum MarkupRules {
    #[default]
    Org,
    Markdown,
}

/// A backtick code span in an Org paragraph or list item. Orgize has no
/// such object, and the renderer never collects inline source blocks, so
/// their kind names these spans.
const BACKTICK_CODE: SyntaxKind = SyntaxKind::INLINE_SRC;

/// A span a document's projection marks literal (`LiteralSpan`): a Markdown
/// code span piece, whose text shows as typed in the code face and whose
/// backtick fences (`Markup::code_fences`) show as emphasis markers do; or
/// a character a backslash escaped, which shows as typed with no face of
/// its own. Orgize objects of these kinds are never collected.
const LITERAL_CODE: SyntaxKind = SyntaxKind::INLINE_CALL;
const LITERAL_ESCAPED: SyntaxKind = SyntaxKind::MACROS;
/// A generated buffer's free text (`LiteralKind::Text`): as typed, like an
/// escaped character, but a bare URL inside it is still a link, so the
/// renderer draws the text between the spans it holds rather than skipping
/// over it.
const LITERAL_TEXT: SyntaxKind = SyntaxKind::COOKIE;
/// A pipe a projection keeps inside a table cell's link destination
/// (`LiteralKind::Protected`). Only the table splitter reads it; it hides
/// no object and is never drawn.
const LITERAL_PROTECTED: SyntaxKind = SyntaxKind::LINE_BREAK;

/// The inline objects of one document and how their markers show.
#[derive(Clone, Copy)]
pub(crate) struct Markup<'a> {
    spans: &'a [InlineSpan],
    entities: &'a [(usize, Box<str>)],
    code_fences: &'a [CodeFences],
    /// Whether emphasis and code markers are left out of the displayed
    /// text: the active theme's `hide-emphasis-markers` when the render
    /// began.
    hide_markers: bool,
    /// Plain rows: a link keeps its target (`[[target][label]]`) and a
    /// target or radio target shows as typed, with no anchor glyph.
    plain: bool,
}

impl<'a> Markup<'a> {
    /// `spans`, with the active theme's markers setting.
    fn new(
        spans: &'a [InlineSpan],
        entities: &'a [(usize, Box<str>)],
        code_fences: &'a [CodeFences],
    ) -> Self {
        Self {
            spans,
            entities,
            code_fences,
            hide_markers: faces::settings().hides_emphasis_markers(),
            plain: false,
        }
    }

    /// The markup drawn for plain rows when `plain`: emphasis, code and
    /// verbatim markers and backtick fences always show as typed,
    /// whatever the theme's `hide-emphasis-markers` says.
    fn plain(self, plain: bool) -> Self {
        Self {
            plain,
            hide_markers: self.hide_markers && !plain,
            ..self
        }
    }
}

impl OrgStructure {
    fn markup(&self) -> Markup<'_> {
        Markup::new(&self.inline, &self.entities, &self.code_fences)
    }
}

const ORG_LATEX_COLOR: FaceId = faces::ORG_LATEX_AND_RELATED;
/// Emphasis and backtick markers in Org text: a very dark grey, just
/// visible, so the markers never hide text but do not draw the eye.
const ORG_MARKER_COLOR: FaceId = faces::ORG_EMPHASIS_MARKER;
/// Superscript and subscript text that has no Unicode script characters.
const ORG_SUPERSCRIPT_COLOR: FaceId = faces::ORG_SUPERSCRIPT;
const ORG_SUBSCRIPT_COLOR: FaceId = faces::ORG_SUBSCRIPT;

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

    /// The keyword's marker, which `KeywordMarkers` shows beside or
    /// instead of it; a file's own keyword takes the TODO or DONE marker
    /// by its side of the `|`.
    fn marker(self) -> Option<&'static str> {
        Some(match self {
            Self::None => return None,
            Self::Todo | Self::OtherTodo => "☐",
            Self::Started => "◧",
            Self::Waiting => "⧗",
            Self::Done | Self::OtherDone => "☑",
            Self::Cancelled => "☒",
        })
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

/// The TODO keywords of one prepared text: the built-in set, then each word
/// its `#+TODO:`, `#+SEQ_TODO:` or `#+TYP_TODO:` lines declare (`A B | C`;
/// without a bar the last word is the done state; fast-access keys such as
/// `NEXT(n)` dropped). This is the one keyword grammar. A document builds it
/// once from its canonical text ([`crate::document::OutlineDocument::todo_keywords`])
/// and every section, the reference parser, the fused renderer and the
/// outline read that table, so a declaration outside a section still applies
/// inside it. Text without a document scans its own lines.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TodoKeywords {
    /// The words, packed: each is a range of `text` and whether it is a
    /// done state.
    text: String,
    words: Vec<(u32, u32, bool)>,
}

impl TodoKeywords {
    /// The built-in keywords alone.
    pub(crate) fn builtin() -> &'static Self {
        static BUILTIN: std::sync::LazyLock<TodoKeywords> = std::sync::LazyLock::new(|| {
            let mut keywords = TodoKeywords {
                text: String::new(),
                words: Vec::new(),
            };
            for word in ["TODO", "STARTED", "WAITING"] {
                keywords.add(word, false);
            }
            for word in ["DONE", "CANCELLED"] {
                keywords.add(word, true);
            }
            keywords
        });
        &BUILTIN
    }

    /// The keywords `source` declares; the built-in table, without
    /// allocating, when it declares none.
    pub(crate) fn scan(source: &str) -> Cow<'static, Self> {
        Self::scan_checked(source, &mut || Ok(())).expect("unchecked keyword scan")
    }

    /// [`Self::scan`], polling `check` at each candidate line so a worker
    /// can stop it.
    pub(crate) fn scan_checked(
        source: &str,
        check: &mut impl FnMut() -> Result<(), String>,
    ) -> Result<Cow<'static, Self>, String> {
        let mut keywords = Cow::Borrowed(Self::builtin());
        let bytes = source.as_bytes();
        // Only `#+` at a line start can declare keywords.
        for at in memchr::memchr_iter(b'#', bytes) {
            if (at > 0 && bytes[at - 1] != b'\n') || bytes.get(at + 1) != Some(&b'+') {
                continue;
            }
            check()?;
            let end = memchr::memchr(b'\n', &bytes[at..]).map_or(bytes.len(), |end| at + end);
            Self::declare(&mut keywords, &source[at..end]);
        }
        Ok(keywords)
    }

    /// Add the words of one `#+TODO:`-style line; any other line adds none.
    fn declare(keywords: &mut Cow<'static, Self>, line: &str) {
        let Some((key, value)) = line.split_once(':') else {
            return;
        };
        if !["#+todo", "#+seq_todo", "#+typ_todo"]
            .iter()
            .any(|name| key.eq_ignore_ascii_case(name))
        {
            return;
        }
        let (active, finished) = value.split_once('|').unwrap_or((value, ""));
        // Without a bar the last keyword is the done state.
        let bare_last = if finished.split_whitespace().next().is_none() {
            active.split_whitespace().next_back()
        } else {
            None
        };
        let active_count = active.split_whitespace().count() - usize::from(bare_last.is_some());
        let words = active
            .split_whitespace()
            .take(active_count)
            .map(|word| (word, false))
            .chain(
                finished
                    .split_whitespace()
                    .chain(bare_last)
                    .map(|word| (word, true)),
            );
        for (word, done) in words {
            let word = word.split('(').next().unwrap_or(word);
            if !word.is_empty() && !keywords.has(word, done) {
                keywords.to_mut().add(word, done);
            }
        }
    }

    fn add(&mut self, word: &str, done: bool) {
        let start = self.text.len() as u32;
        self.text.push_str(word);
        self.words.push((start, self.text.len() as u32, done));
    }

    fn has(&self, word: &str, done: bool) -> bool {
        self.words.iter().any(|&(start, end, known)| {
            known == done && &self.text[start as usize..end as usize] == word
        })
    }

    /// `Some(done)` when `word` is a keyword; the active list first, as
    /// orgize searches it.
    pub(crate) fn kind(&self, word: &str) -> Option<bool> {
        if self.has(word, false) {
            Some(false)
        } else if self.has(word, true) {
            Some(true)
        } else {
            None
        }
    }

    /// The active and done lists, in declaration order, as orgize's
    /// `ParseConfig` takes them.
    pub(crate) fn parse_lists(&self) -> (Vec<String>, Vec<String>) {
        let list = |done: bool| {
            self.words
                .iter()
                .filter(|word| word.2 == done)
                .map(|&(start, end, _)| self.text[start as usize..end as usize].to_owned())
                .collect()
        };
        (list(false), list(true))
    }
}

#[repr(C)]
pub(crate) struct HeadingMeta {
    pub(crate) offset: usize,
    pub(crate) level: usize,
    title_offset: usize,
    title_len: usize,
    title_start: usize,
    /// Bytes of `:tags:` stored in the arena right after the title.
    tags_len: usize,
    /// Exact start and UTF-8 byte length of a parsed priority cookie.
    priority_start: usize,
    keyword: TodoKeyword,
    priority_len: u8,
    /// The heading's fold, when it hides text: a body fold over an empty
    /// body, or a children fold on a heading without children, hides
    /// nothing and draws no marker.
    fold: Option<Fold>,
}

impl HeadingMeta {
    pub(crate) fn title_range(&self) -> std::ops::Range<usize> {
        self.title_start..self.title_start + self.title_len
    }
}

const _: () = assert!(std::mem::size_of::<HeadingMeta>() == 8 * std::mem::size_of::<usize>());

#[derive(Default)]
pub(crate) struct HeadingArena {
    pub(crate) items: Vec<HeadingMeta>,
    titles: String,
}

impl HeadingArena {
    pub(crate) fn title(&self, item: &HeadingMeta) -> &str {
        &self.titles[item.title_offset..item.title_offset + item.title_len]
    }

    fn tags(&self, item: &HeadingMeta) -> &str {
        let start = item.title_offset + item.title_len;
        &self.titles[start..start + item.tags_len]
    }

    /// The heading's TODO keyword as written, including a file's own.
    pub(crate) fn keyword<'a>(&self, item: &HeadingMeta, source: &'a str) -> Option<&'a str> {
        if item.keyword == TodoKeyword::None {
            return None;
        }
        source
            .get(item.offset + item.level..)?
            .split_whitespace()
            .next()
    }

    pub(crate) fn before(&self, offset: usize) -> Option<&HeadingMeta> {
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
pub(crate) struct DrawerRange {
    pub(crate) start: usize,
    pub(crate) end: usize,
    pub(crate) properties: bool,
    logbook: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct HeadingRow {
    pub(crate) row: usize,
    pub(crate) offset: usize,
    pub(crate) level: usize,
    pub(crate) title: String,
}

/// A link or anchor a render drew in the link or anchor face, in drawing
/// order: its target as a range of the rendered source. The link hits are
/// the drawn faces matched to these in order, so nothing finds the links
/// again. Both renderers write them as they draw, and a table writes a
/// row's cells in the order its wrapped rows show them
/// ([`take_cell_drawn`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Drawn {
    pub(crate) target: (usize, usize),
    pub(crate) anchor: bool,
    /// A link that owns its target text instead of naming a source range:
    /// an index into [`RenderOutput::owned_targets`], with an empty `target`
    /// range. Use [`RenderOutput::drawn_target`] to read either kind.
    pub(crate) owned: Option<u32>,
}

impl Drawn {
    pub(crate) fn link(start: usize, end: usize) -> Self {
        Self {
            target: (start, end),
            anchor: false,
            owned: None,
        }
    }

    /// A link whose target is `RenderOutput::owned_targets[index]`.
    pub(crate) fn owned(index: u32) -> Self {
        Self {
            target: (0, 0),
            anchor: false,
            owned: Some(index),
        }
    }

    pub(crate) fn anchor(start: usize, end: usize) -> Self {
        Self {
            target: (start, end),
            anchor: true,
            owned: None,
        }
    }

    /// The target as link following names it: a link's text, or `#name`
    /// for an anchor.
    pub(crate) fn target_text(self, source: &str) -> String {
        let text = source.get(self.target.0..self.target.1).unwrap_or("");
        if self.anchor {
            format!("#{text}")
        } else {
            text.to_owned()
        }
    }
}

/// A drawn link or anchor on a row: the row, its columns, and what it goes
/// to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RowLink {
    pub(crate) row: usize,
    pub(crate) start: usize,
    pub(crate) end: usize,
    /// UTF-8 byte span in the plain displayed row, independent of cell widths.
    pub(crate) plain: (usize, usize),
    pub(crate) drawn: Drawn,
}

/// What a window reads from the rendered rows besides drawing them, filled
/// by [`RenderOutput::index_rows`]: where each row is in the text, the rows
/// without their escapes (what search matches), and the link hits. Its
/// buffers are kept between relayouts, so a warm one allocates nothing.
#[derive(Clone, Default)]
pub(crate) struct RowIndex {
    rows: Vec<(usize, usize)>,
    plain: String,
    plain_rows: Vec<(usize, usize)>,
    /// Output-style slices translated once during row indexing. No source facts.
    plain_segments: Vec<(usize, usize, usize)>,
    position_runs: Vec<provenance::Run>,
    source_order: Vec<usize>,
    /// Visible endpoints encode a plain/original-blank run reference and end.
    visible_boundaries: Vec<usize>,
    /// Copied runs by source start, with the longest prefix run for overlap.
    visible_copies: Vec<(usize, usize)>,
    visible_replacements: Vec<usize>,
    links: Vec<RowLink>,
    /// Wide linked glyph leads, for rejecting an erased clipped half.
    wide_link_glyphs: Vec<(usize, usize)>,
    /// The link each table cell of the current table line drew last, which
    /// that cell's continuation rows go on.
    cell_links: Vec<Option<Drawn>>,
}

/// Moves the links and anchors one table cell draws in `segment` (a piece of
/// one of its wrapped rows) from the cell's own list, `pending`, from
/// `*next` on, to `drawn`. A table renders each cell once, which writes its
/// links in cell order, then shows the cells of a wrapped row side by side;
/// taking each cell's links as its rows are written keeps `drawn` in the
/// order the rows show the faces. A face a segment does not write (two
/// links run together in one style) leaves its link untaken, so a cell
/// never takes another cell's links.
pub(crate) fn take_cell_drawn(
    segment: &str,
    pending: &[Drawn],
    next: &mut usize,
    drawn: &mut Vec<Drawn>,
) {
    if *next >= pending.len() {
        return;
    }
    let link = faces::LINK.ansi.as_bytes();
    let anchor = ORG_ANCHOR_STYLE.ansi.as_bytes();
    let bytes = segment.as_bytes();
    let mut at = 0;
    while let Some(relative) = memchr::memchr(0x1b, &bytes[at..]) {
        let start = at + relative;
        let end = ov_text::escape_end(bytes, start);
        let sequence = &bytes[start..end];
        if sequence == link || sequence == anchor {
            if let Some(entry) = pending.get(*next) {
                drawn.push(*entry);
            }
            *next += 1;
        }
        at = end;
    }
}

#[derive(Default)]
pub(crate) struct RenderOutput {
    conversion_layout: conversion::Layout,
    pub(crate) provenance: Vec<provenance::Run>,
    map_revision: Option<(crate::document::PreparedRevision, usize)>,
    map_layout: u64,
    #[cfg(test)]
    recipe_index_layout: Option<u64>,
    #[cfg(test)]
    recipe_source_complete: bool,
    pub(crate) text: String,
    pub(crate) headings: Vec<HeadingRow>,
    pub(crate) source_first_lines: Vec<Option<usize>>,
    pub(crate) source_lines: Vec<Option<usize>>,
    pub(crate) code_blocks: Vec<CodeBlockSpan>,
    /// Why the fused pass refused this text, when the reference renderer
    /// drew it instead.
    pub(crate) fallback: Option<Unsupported>,
    /// The links and anchors drawn, in drawing order; written only by a
    /// coloured render.
    pub(crate) drawn: Vec<Drawn>,
    /// Target texts of the [`Drawn::owned`] links, such as the card links
    /// the title rows add above the rendered source.
    pub(crate) owned_targets: Vec<String>,
    /// Filled by [`RenderOutput::index_rows`].
    index: RowIndex,
    row_face_spans: Vec<RowFace>,
    row_face_rows: Vec<std::ops::Range<usize>>,
    row_action_spans: Vec<RowAction>,
    row_action_rows: Vec<std::ops::Range<usize>>,
}

#[cfg(test)]
enum RecipeQuery<T> {
    Unsupported,
    Proved(Option<T>),
}

impl RenderOutput {
    /// Copy immutable prepared rows and their correspondence on a worker.
    /// UI adoption moves the result; it never clones this bulk payload.
    pub(crate) fn copy_prepared(
        &self,
        permit: &crate::worker::WorkerPermit,
    ) -> Result<Self, String> {
        permit.check()?;
        let copied = Self {
            conversion_layout: self.conversion_layout.clone(),
            provenance: self.provenance.clone(),
            map_revision: self.map_revision.clone(),
            map_layout: self.map_layout,
            text: self.text.clone(),
            headings: self.headings.clone(),
            source_first_lines: self.source_first_lines.clone(),
            source_lines: self.source_lines.clone(),
            code_blocks: self.code_blocks.clone(),
            fallback: self.fallback,
            drawn: self.drawn.clone(),
            owned_targets: self.owned_targets.clone(),
            index: self.index.clone(),
            row_face_spans: self.row_face_spans.clone(),
            row_face_rows: self.row_face_rows.clone(),
            row_action_spans: self.row_action_spans.clone(),
            row_action_rows: self.row_action_rows.clone(),
            #[cfg(test)]
            recipe_index_layout: self.recipe_index_layout,
            #[cfg(test)]
            recipe_source_complete: self.recipe_source_complete,
        };
        permit.check()?;
        Ok(copied)
    }
    /// The borrowed text of a drawn link's target, without an anchor's `#`.
    pub(crate) fn drawn_target_str<'a>(&'a self, drawn: Drawn, source: &'a str) -> Option<&'a str> {
        match drawn.owned {
            Some(index) => self.owned_targets.get(index as usize).map(String::as_str),
            None => source.get(drawn.target.0..drawn.target.1),
        }
    }
    /// A drawn link's target as link following names it, whether it owns its
    /// text or names a range of `source`; an anchor gets its `#`.
    pub(crate) fn drawn_target(&self, drawn: Drawn, source: &str) -> String {
        match drawn.owned {
            Some(index) => self
                .owned_targets
                .get(index as usize)
                .cloned()
                .unwrap_or_default(),
            None => drawn.target_text(source),
        }
    }
    pub(crate) fn shift_position_layout(&mut self, bytes: usize) {
        self.conversion_layout.shift(bytes);
    }
    pub(crate) fn bind_positions(
        &mut self,
        document: &crate::document::OutlineDocument,
        base: usize,
    ) {
        self.map_revision = Some((document.revision(), base));
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        self.map_layout = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        #[cfg(test)]
        {
            self.recipe_source_complete = self
                .conversion_layout
                .covers_source_rows(&self.provenance, base);
            if self.conversion_layout.positions_ready() {
                self.recipe_index_layout = Some(self.map_layout);
            }
        }
    }
    pub(crate) fn position_layout(&self) -> u64 {
        self.map_layout
    }
    #[cfg(test)]
    fn recipe_source_boundary(
        &self,
        document: &crate::document::OutlineDocument,
        base: usize,
        position: &crate::document::PreparedPosition,
    ) -> Option<conversion::RawBoundary> {
        let (revision, map_base) = self.map_revision.as_ref()?;
        if revision != position.revision()
            || *revision != document.revision()
            || *map_base != base
            || self.recipe_index_layout != Some(self.map_layout)
            || !self.conversion_layout.positions_ready()
        {
            return None;
        }
        self.conversion_layout
            .source_boundary(position.byte(), position.affinity())
    }
    #[cfg(test)]
    fn recipe_query<T>(
        &self,
        document: &crate::document::OutlineDocument,
        base: usize,
        position: Option<&crate::document::PreparedPosition>,
        query: impl FnOnce(&conversion::Layout) -> Option<T>,
    ) -> RecipeQuery<T> {
        let Some((revision, map_base)) = self.map_revision.as_ref() else {
            return RecipeQuery::Proved(None);
        };
        if *revision != document.revision()
            || *map_base != base
            || position.is_some_and(|point| point.revision() != revision)
        {
            return RecipeQuery::Proved(None);
        }
        if self
            .recipe_index_layout
            .is_some_and(|generation| generation != self.map_layout)
            || (self.recipe_index_layout.is_some() && !self.conversion_layout.positions_ready())
        {
            return RecipeQuery::Proved(None);
        }
        // An initial, unindexed output has no recorded recipe generation.
        // Unsupported producers may use retained maps; a stale index may not.
        if self.recipe_index_layout.is_none() || !self.recipe_source_complete {
            return RecipeQuery::Unsupported;
        }
        RecipeQuery::Proved(query(&self.conversion_layout))
    }

    #[cfg(test)]
    fn recipe_window(&self, row: usize) -> Option<std::ops::Range<usize>> {
        let &(start, _) = self.index.rows.get(row)?;
        let end = self
            .index
            .rows
            .get(row + 1)
            .map_or(self.text.len(), |(start, _)| *start);
        Some(start..end)
    }

    #[cfg(test)]
    fn mapped_boundary(
        &self,
        document: &crate::document::OutlineDocument,
        base: usize,
        position: &crate::document::PreparedPosition,
    ) -> Option<conversion::RawBoundary> {
        match self.recipe_query(document, base, Some(position), |layout| {
            layout.source_boundary(position.byte(), position.affinity())
        }) {
            RecipeQuery::Proved(result) => result,
            RecipeQuery::Unsupported => {
                self.positioned_boundary(document, base, position)
                    .map(|(run, rendered)| conversion::RawBoundary {
                        kind: run.kind,
                        source: position.byte(),
                        rendered,
                    })
            }
        }
    }

    #[cfg(not(test))]
    pub(crate) fn nearest_visible_position(
        &self,
        document: &crate::document::OutlineDocument,
        base: usize,
        position: &crate::document::PreparedPosition,
    ) -> Option<crate::document::PreparedPosition> {
        self.nearest_visible_position_legacy(document, base, position)
    }

    #[cfg(test)]
    pub(crate) fn nearest_visible_position(
        &self,
        document: &crate::document::OutlineDocument,
        base: usize,
        position: &crate::document::PreparedPosition,
    ) -> Option<crate::document::PreparedPosition> {
        match self.recipe_query(document, base, Some(position), |layout| {
            layout.nearest_visible(
                position.byte(),
                position.affinity(),
                &self.index.plain_segments,
            )
        }) {
            RecipeQuery::Proved(result) => {
                result.and_then(|value| document.position(value.byte, value.affinity))
            }
            RecipeQuery::Unsupported => {
                self.nearest_visible_position_legacy(document, base, position)
            }
        }
    }

    #[cfg(not(test))]
    pub(crate) fn row_for_position(
        &self,
        document: &crate::document::OutlineDocument,
        base: usize,
        position: &crate::document::PreparedPosition,
    ) -> Option<usize> {
        self.row_for_position_legacy(document, base, position)
    }

    #[cfg(test)]
    pub(crate) fn row_for_position(
        &self,
        document: &crate::document::OutlineDocument,
        base: usize,
        position: &crate::document::PreparedPosition,
    ) -> Option<usize> {
        let boundary = self.mapped_boundary(document, base, position)?;
        self.row_at_boundary(boundary.rendered, position.affinity())
    }

    fn row_at_boundary(
        &self,
        rendered: usize,
        affinity: crate::document::Affinity,
    ) -> Option<usize> {
        let row = self.index.rows.partition_point(|(_, end)| {
            if affinity == crate::document::Affinity::After {
                *end < rendered
            } else {
                *end <= rendered
            }
        });
        self.index
            .rows
            .get(row)
            .filter(|(start, end)| *start <= rendered && rendered <= *end)
            .map(|_| row)
            .or_else(|| {
                row.checked_sub(1)
                    .filter(|previous| self.index.rows[*previous].1 == rendered)
            })
    }

    #[cfg(test)]
    fn plain_boundary_for_position_kind(
        &self,
        document: &crate::document::OutlineDocument,
        base: usize,
        position: &crate::document::PreparedPosition,
        include_copied: bool,
    ) -> Option<(usize, usize)> {
        let boundary = self.mapped_boundary(document, base, position)?;
        if !include_copied
            && !matches!(
                boundary.kind,
                provenance::Kind::Hidden | provenance::Kind::Replacement
            )
        {
            return None;
        }
        let row = self.row_at_boundary(boundary.rendered, position.affinity())?;
        self.plain_boundary_at(row, boundary.rendered)
    }

    #[cfg(not(test))]
    pub(crate) fn plain_boundary_on_row_for_position(
        &self,
        document: &crate::document::OutlineDocument,
        base: usize,
        position: &crate::document::PreparedPosition,
        row: usize,
    ) -> Option<(usize, usize)> {
        self.plain_boundary_on_row_for_position_legacy(document, base, position, row)
    }

    #[cfg(test)]
    pub(crate) fn plain_boundary_on_row_for_position(
        &self,
        document: &crate::document::OutlineDocument,
        base: usize,
        position: &crate::document::PreparedPosition,
        row: usize,
    ) -> Option<(usize, usize)> {
        match self.recipe_query(document, base, Some(position), |layout| {
            if let Some(boundary) = layout.source_boundary(position.byte(), position.affinity()) {
                if self.row_at_boundary(boundary.rendered, position.affinity()) == Some(row) {
                    return Some(boundary);
                }
            }
            layout.replacement_boundary_on_row(
                self.recipe_window(row)?,
                position.byte(),
                position.affinity(),
            )
        }) {
            RecipeQuery::Proved(result) => {
                result.and_then(|value| self.plain_boundary_at(row, value.rendered))
            }
            RecipeQuery::Unsupported => {
                self.plain_boundary_on_row_for_position_legacy(document, base, position, row)
            }
        }
    }

    #[cfg(not(test))]
    pub(crate) fn contains_position(
        &self,
        document: &crate::document::OutlineDocument,
        base: usize,
        row: usize,
        position: &crate::document::PreparedPosition,
    ) -> bool {
        self.contains_position_legacy(document, base, row, position)
    }

    #[cfg(test)]
    pub(crate) fn contains_position(
        &self,
        document: &crate::document::OutlineDocument,
        base: usize,
        row: usize,
        position: &crate::document::PreparedPosition,
    ) -> bool {
        match self.recipe_query(document, base, Some(position), |layout| {
            if layout
                .source_boundary(position.byte(), position.affinity())
                .is_some_and(|boundary| {
                    self.row_at_boundary(boundary.rendered, position.affinity()) == Some(row)
                })
            {
                return Some(true);
            }
            Some(self.recipe_window(row).is_some_and(|window| {
                layout
                    .replacement_boundary_on_row(window, position.byte(), position.affinity())
                    .is_some()
            }))
        }) {
            RecipeQuery::Proved(result) => result.unwrap_or(false),
            RecipeQuery::Unsupported => {
                self.contains_position_legacy(document, base, row, position)
            }
        }
    }

    #[cfg(not(test))]
    pub(crate) fn row_boundary_position(
        &self,
        document: &crate::document::OutlineDocument,
        base: usize,
        row: usize,
        after: bool,
    ) -> Option<crate::document::PreparedPosition> {
        self.row_boundary_position_legacy(document, base, row, after)
    }

    #[cfg(test)]
    pub(crate) fn row_boundary_position(
        &self,
        document: &crate::document::OutlineDocument,
        base: usize,
        row: usize,
        after: bool,
    ) -> Option<crate::document::PreparedPosition> {
        match self.recipe_query(document, base, None, |layout| {
            layout.row_endpoint(self.recipe_window(row)?, after, &self.index.plain_segments)
        }) {
            RecipeQuery::Proved(result) => {
                result.and_then(|value| document.position(value.byte, value.affinity))
            }
            RecipeQuery::Unsupported => {
                self.row_boundary_position_legacy(document, base, row, after)
            }
        }
    }

    fn visible_run(&self, encoded: usize) -> &provenance::Run {
        if encoded.is_multiple_of(2) {
            &self.index.position_runs[encoded / 2]
        } else {
            &self.provenance[encoded / 2]
        }
    }
    /// Reconcile a hidden source point with the nearest proved visible source
    /// boundary. The cold row index owns all sorting; UI lookup allocates nothing.
    fn nearest_visible_position_legacy(
        &self,
        document: &crate::document::OutlineDocument,
        base: usize,
        position: &crate::document::PreparedPosition,
    ) -> Option<crate::document::PreparedPosition> {
        use crate::document::Affinity;
        let (revision, map_base) = self.map_revision.as_ref()?;
        if revision != position.revision() || *revision != document.revision() || *map_base != base
        {
            return None;
        }
        let byte = position.byte();
        let copies = &self.index.visible_copies;
        let at = copies.partition_point(|(index, _)| {
            base.saturating_add(self.visible_run(*index).source.start) <= byte
        });
        if let Some((_, longest)) = at.checked_sub(1).and_then(|at| copies.get(at)) {
            let run = self.visible_run(*longest);
            if byte <= base.checked_add(run.source.end)? {
                return document.position(byte, position.affinity());
            }
        }
        let replacements = &self.index.visible_replacements;
        let at = replacements.partition_point(|index| {
            base.saturating_add(self.visible_run(*index).source.end) <= byte
        });
        if let Some(run) = replacements.get(at).map(|index| self.visible_run(*index)) {
            let start = base.checked_add(run.source.start)?;
            let end = base.checked_add(run.source.end)?;
            if start < byte && byte < end {
                let before = byte - start;
                let after = end - byte;
                return if before < after
                    || (before == after && position.affinity() == Affinity::Before)
                {
                    document.position(start, Affinity::Before)
                } else {
                    document.position(end, Affinity::After)
                };
            }
        }
        let boundaries = &self.index.visible_boundaries;
        let boundary = |encoded: usize| {
            let run = self.visible_run(encoded / 2);
            if encoded.is_multiple_of(2) {
                run.source.start
            } else {
                run.source.end
            }
        };
        let at =
            boundaries.partition_point(|encoded| base.saturating_add(boundary(*encoded)) < byte);
        let following = boundaries.get(at).copied();
        let previous = at.checked_sub(1).and_then(|at| boundaries.get(at)).copied();
        let encoded = match (previous, following) {
            (Some(previous), Some(following)) => {
                let before = base.checked_add(boundary(previous))?;
                let after = base.checked_add(boundary(following))?;
                let before_distance = byte.abs_diff(before);
                let after_distance = byte.abs_diff(after);
                if before_distance < after_distance
                    || (before_distance == after_distance && position.affinity() == Affinity::After)
                {
                    previous
                } else {
                    following
                }
            }
            (Some(previous), None) => previous,
            (None, Some(following)) => following,
            (None, None) => return None,
        };
        document.position(
            base.checked_add(boundary(encoded))?,
            if encoded.is_multiple_of(2) {
                Affinity::Before
            } else {
                Affinity::After
            },
        )
    }
    /// Convert producer runs into plain byte runs for just the addressed row.
    /// Source order is irrelevant: lookup follows the rendered order.
    pub(crate) fn row_position_runs(
        &self,
        document: &crate::document::OutlineDocument,
        row: usize,
        base: usize,
        runs: &mut Vec<provenance::Run>,
    ) {
        runs.clear();
        if !self
            .map_revision
            .as_ref()
            .is_some_and(|(revision, map_base)| {
                *revision == document.revision() && *map_base == base
            })
        {
            return;
        }
        let Some(&(start, end)) = self.index.plain_rows.get(row) else {
            return;
        };
        if start == end {
            if let Some(run) = self.blank_row_run(row) {
                runs.push(provenance::Run {
                    kind: run.kind,
                    rendered: 0..0,
                    source: base + run.source.start..base + run.source.end,
                });
            }
            return;
        }
        let first = self
            .index
            .position_runs
            .partition_point(|run| run.rendered.end <= start);
        for source in self.index.position_runs[first..]
            .iter()
            .take_while(|run| run.rendered.start < end)
        {
            let from = source.rendered.start.max(start);
            let to = source.rendered.end.min(end);
            if from < to {
                runs.push(provenance::Run {
                    kind: source.kind,
                    rendered: from - start..to - start,
                    source: {
                        let source = source.source_slice(from..to);
                        base + source.start..base + source.end
                    },
                });
            }
        }
        // Decorated empty content rows retain an original zero-width producer
        // proof. Resolve it within this raw row before translating its exact
        // boundary; adjacent plain rows may share an identical plain offset.
        if let Some(&(raw_start, raw_end)) = self.index.rows.get(row) {
            let first = self
                .provenance
                .partition_point(|run| run.rendered.end < raw_start);
            for run in self.provenance[first..]
                .iter()
                .take_while(|run| run.rendered.start < raw_end)
            {
                if run.kind != provenance::Kind::Copied
                    || !run.rendered.is_empty()
                    || !run.source.is_empty()
                {
                    continue;
                }
                let at = self
                    .index
                    .plain_segments
                    .partition_point(|(_, end, _)| *end < run.rendered.start);
                if let Some(&(from, _, plain)) =
                    self.index.plain_segments.get(at).filter(|(from, to, _)| {
                        *from <= run.rendered.start && run.rendered.start <= *to
                    })
                {
                    let boundary = plain + run.rendered.start - from;
                    if start <= boundary && boundary <= end {
                        runs.push(provenance::Run {
                            kind: provenance::Kind::Copied,
                            rendered: boundary - start..boundary - start,
                            source: base + run.source.start..base + run.source.start,
                        });
                    }
                }
            }
        }
    }
    fn blank_row_run(&self, row: usize) -> Option<&provenance::Run> {
        let &(start, end) = self.index.rows.get(row)?;
        if start != end {
            return None;
        }
        let first = self
            .provenance
            .partition_point(|run| run.rendered.end < start);
        self.provenance[first..]
            .iter()
            .take_while(|run| run.rendered.start <= start)
            .find(|run| {
                run.kind == provenance::Kind::Copied
                    && run.rendered == (start..start)
                    && run.source.is_empty()
            })
    }
    /// First or last painted source boundary on an indexed row. Decorations
    /// and hidden syntax do not supply a point. No row decoding is repeated.
    fn row_boundary_position_legacy(
        &self,
        document: &crate::document::OutlineDocument,
        base: usize,
        row: usize,
        after: bool,
    ) -> Option<crate::document::PreparedPosition> {
        let (revision, map_base) = self.map_revision.as_ref()?;
        if *revision != document.revision() || *map_base != base {
            return None;
        }
        let &(start, end) = self.index.plain_rows.get(row)?;
        if start == end {
            let run = self.blank_row_run(row)?;
            return document.position(
                base + run.source.start,
                if after {
                    crate::document::Affinity::After
                } else {
                    crate::document::Affinity::Before
                },
            );
        }
        let first = self
            .index
            .position_runs
            .partition_point(|run| run.rendered.end <= start);
        let runs = &self.index.position_runs[first..];
        let mut selected = None;
        for run in runs.iter().take_while(|run| run.rendered.start < end) {
            if !run.kind.has_source() || run.kind == provenance::Kind::Hidden {
                continue;
            }
            let from = run.rendered.start.max(start);
            let to = run.rendered.end.min(end);
            if from >= to {
                continue;
            }
            let offset = if after { to } else { from };
            selected = document.position(
                base + run.boundary(offset, after),
                if after {
                    crate::document::Affinity::After
                } else {
                    crate::document::Affinity::Before
                },
            );
            if !after && selected.is_some() {
                break;
            }
        }
        selected
    }
    fn positioned_boundary(
        &self,
        document: &crate::document::OutlineDocument,
        base: usize,
        position: &crate::document::PreparedPosition,
    ) -> Option<(&provenance::Run, usize)> {
        let (revision, map_base) = self.map_revision.as_ref()?;
        if revision != position.revision() || *revision != document.revision() || *map_base != base
        {
            return None;
        }
        let byte = position.byte().checked_sub(base)?;
        let order = &self.index.source_order;
        let index = if order.is_empty() {
            self.provenance
                .partition_point(|run| run.source.end <= byte)
        } else {
            order.partition_point(|index| self.provenance[*index].source.end <= byte)
        };
        let at = |index: usize| {
            self.provenance.get(if order.is_empty() {
                index
            } else {
                *order.get(index)?
            })
        };
        let previous = index
            .checked_sub(1)
            .and_then(at)
            .filter(|run| run.source.end == byte);
        let following = at(index).filter(|run| run.source.contains(&byte));
        let run = if position.affinity() == crate::document::Affinity::After {
            previous.or(following)
        } else {
            following.or(previous)
        }?;
        let rendered = match run.kind {
            provenance::Kind::Copied => run.rendered.start + byte - run.source.start,
            provenance::Kind::Replacement if byte == run.source.start => run.rendered.start,
            provenance::Kind::Replacement if byte == run.source.end => run.rendered.end,
            provenance::Kind::Replacement => return None,
            provenance::Kind::Hidden => run.rendered.start,
            provenance::Kind::Decoration | provenance::Kind::Appearance => return None,
        };
        Some((run, rendered))
    }

    fn row_for_position_legacy(
        &self,
        document: &crate::document::OutlineDocument,
        base: usize,
        position: &crate::document::PreparedPosition,
    ) -> Option<usize> {
        let (_, rendered) = self.positioned_boundary(document, base, position)?;
        self.row_at_boundary(rendered, position.affinity())
    }
    /// A display proxy exists only where producer evidence proves hidden syntax
    /// or an endpoint of a converted value. Source point remains unchanged.
    #[cfg(test)]
    pub(crate) fn display_boundary_for_position(
        &self,
        document: &crate::document::OutlineDocument,
        base: usize,
        position: &crate::document::PreparedPosition,
    ) -> Option<(usize, usize)> {
        self.plain_boundary_for_position_kind(document, base, position, false)
    }

    /// The displayed cell boundary for a source point whose visible producer
    /// is proved. Unlike `display_boundary_for_position`, this also maps
    /// copied visible text for cursor placement and search origins.
    pub(crate) fn presented_boundary_for_position(
        &self,
        document: &crate::document::OutlineDocument,
        base: usize,
        position: &crate::document::PreparedPosition,
    ) -> Option<(usize, usize)> {
        #[cfg(test)]
        {
            let boundary = self.mapped_boundary(document, base, position)?;
            if !boundary.kind.has_source()
                || matches!(
                    boundary.kind,
                    provenance::Kind::Decoration | provenance::Kind::Appearance
                )
            {
                return None;
            }
            let row = self.row_at_boundary(boundary.rendered, position.affinity())?;
            self.plain_boundary_at(row, boundary.rendered)
        }
        #[cfg(not(test))]
        {
            let (run, rendered) = self.positioned_boundary(document, base, position)?;
            if !run.kind.has_source()
                || matches!(
                    run.kind,
                    provenance::Kind::Decoration | provenance::Kind::Appearance
                )
            {
                return None;
            }
            let row = self.row_for_position_legacy(document, base, position)?;
            self.plain_boundary_at(row, rendered)
        }
    }

    /// Resolve a replacement fragment within the addressed displayed row.
    fn plain_boundary_on_row_for_position_legacy(
        &self,
        document: &crate::document::OutlineDocument,
        base: usize,
        position: &crate::document::PreparedPosition,
        row: usize,
    ) -> Option<(usize, usize)> {
        if let Some(boundary) =
            self.plain_boundary_for_position_kind_legacy(document, base, position, true)
        {
            if boundary.0 == row {
                return Some(boundary);
            }
        }
        let (revision, map_base) = self.map_revision.as_ref()?;
        if revision != position.revision() || *revision != document.revision() || *map_base != base
        {
            return None;
        }
        let byte = position.byte().checked_sub(base)?;
        let &(start, end) = self.index.rows.get(row)?;
        let first = self
            .provenance
            .partition_point(|run| run.rendered.end <= start);
        let run = self.provenance[first..]
            .iter()
            .take_while(|run| run.rendered.start < end)
            .find(|run| {
                run.kind == provenance::Kind::Replacement
                    && ((position.affinity() == crate::document::Affinity::Before
                        && byte == run.source.start)
                        || (position.affinity() == crate::document::Affinity::After
                            && byte == run.source.end))
            })?;
        let rendered = if position.affinity() == crate::document::Affinity::Before {
            run.rendered.start.max(start)
        } else {
            run.rendered.end.min(end)
        };
        self.plain_boundary_at(row, rendered)
    }

    fn plain_boundary_for_position_kind_legacy(
        &self,
        document: &crate::document::OutlineDocument,
        base: usize,
        position: &crate::document::PreparedPosition,
        include_copied: bool,
    ) -> Option<(usize, usize)> {
        let (run, rendered) = self.positioned_boundary(document, base, position)?;
        if !include_copied
            && !matches!(
                run.kind,
                provenance::Kind::Hidden | provenance::Kind::Replacement
            )
        {
            return None;
        }
        let row = self.row_for_position_legacy(document, base, position)?;
        self.plain_boundary_at(row, rendered)
    }

    fn plain_boundary_at(&self, row: usize, rendered: usize) -> Option<(usize, usize)> {
        let &(raw_start, raw_end) = self.index.rows.get(row)?;
        let &(plain_start, plain_end) = self.index.plain_rows.get(row)?;
        let spans = &self.index.plain_segments;
        let next = spans.partition_point(|(_, end, _)| *end < rendered);
        let plain = match spans.get(next) {
            Some(&(start, end, plain)) if start <= rendered && rendered <= end => {
                plain + rendered - start
            }
            Some(&(start, _, plain)) if raw_start <= start && start <= raw_end => plain,
            _ => plain_end,
        };
        (plain_start <= plain && plain <= plain_end).then_some((row, plain - plain_start))
    }

    fn contains_position_legacy(
        &self,
        document: &crate::document::OutlineDocument,
        base: usize,
        row: usize,
        position: &crate::document::PreparedPosition,
    ) -> bool {
        if self.row_for_position_legacy(document, base, position) == Some(row) {
            return true;
        }
        let Some((revision, map_base)) = self.map_revision.as_ref() else {
            return false;
        };
        if revision != position.revision() || *revision != document.revision() || *map_base != base
        {
            return false;
        }
        let Some(byte) = position.byte().checked_sub(base) else {
            return false;
        };
        let Some(&(start, end)) = self.index.rows.get(row) else {
            return false;
        };
        // Canonical landing selects the first/last replacement fragment. A
        // presented click can legitimately belong to any fragment of that same
        // syntax, so membership checks only the addressed row's overlaps.
        let first = self
            .provenance
            .partition_point(|run| run.rendered.end <= start);
        self.provenance[first..]
            .iter()
            .take_while(|run| run.rendered.start < end)
            .any(|run| {
                run.kind == provenance::Kind::Replacement
                    && ((position.affinity() == crate::document::Affinity::Before
                        && byte == run.source.start)
                        || (position.affinity() == crate::document::Affinity::After
                            && byte == run.source.end))
            })
    }
    /// Read a producer-emitted source byte. ANSI faces consume no text bytes;
    /// explicit unmapped output never borrows a neighboring run's source.
    #[cfg(test)]
    pub(crate) fn position_at_plain_byte(
        &self,
        document: &crate::document::OutlineDocument,
        base: usize,
        row: usize,
        byte: usize,
    ) -> Option<crate::document::PreparedPosition> {
        let plain_end = self.index.plain_rows.get(row)?.1;
        self.position_at_plain_byte_with_affinity(
            document,
            base,
            row,
            byte,
            if self.index.plain_rows.get(row)?.0.checked_add(byte)? == plain_end {
                crate::document::Affinity::After
            } else {
                crate::document::Affinity::Before
            },
        )
    }

    pub(crate) fn position_at_plain_byte_with_affinity(
        &self,
        document: &crate::document::OutlineDocument,
        base: usize,
        row: usize,
        byte: usize,
        affinity: crate::document::Affinity,
    ) -> Option<crate::document::PreparedPosition> {
        let (revision, map_base) = self.map_revision.as_ref()?;
        if *revision != document.revision() || *map_base != base {
            return None;
        }
        let (start, end) = *self.index.rows.get(row)?;
        let (plain_start, plain_end) = *self.index.plain_rows.get(row)?;
        let plain = plain_start.checked_add(byte)?;
        if plain > plain_end || !self.index.plain.is_char_boundary(plain) {
            return None;
        }
        let spans = &self.index.plain_segments;
        let first = spans.partition_point(|(from, to, at)| at + (to - from) < plain);
        let mut candidates = spans
            .iter()
            .skip(first)
            .take_while(|(from, _to, at)| from <= &end && *at <= plain)
            .filter(|(from, to, at)| {
                *from >= start && *to <= end && *at <= plain && plain <= *at + (*to - *from)
            });
        let segment = match affinity {
            crate::document::Affinity::After => candidates.next(),
            crate::document::Affinity::Before => candidates.last(),
        }?;
        let (from, to, at) = *segment;
        if from < start || to > end {
            return None;
        }
        let rendered = from + plain - at;
        let run_index = self
            .provenance
            .partition_point(|run| run.rendered.end <= rendered);
        let containing = self.provenance.get(run_index).filter(|run| {
            run.rendered.start < rendered
                && rendered < run.rendered.end
                && run.kind.has_source()
                && run.kind != provenance::Kind::Hidden
        });
        if let Some(run) = containing {
            return document.position(
                base + run.boundary(rendered, affinity == crate::document::Affinity::After),
                affinity,
            );
        }
        use crate::document::Affinity;
        use provenance::Kind;
        let index = self
            .provenance
            .partition_point(|run| run.rendered.end <= rendered);
        let run = match affinity {
            Affinity::After => {
                let mut cursor = index;
                let mut found = None;
                while let Some(run) = cursor.checked_sub(1).and_then(|i| self.provenance.get(i)) {
                    cursor -= 1;
                    if run.rendered.end != rendered {
                        break;
                    }
                    if run.kind == Kind::Hidden && run.rendered.is_empty() {
                        continue;
                    }
                    if run.kind == Kind::Appearance || run.kind == Kind::Decoration {
                        break;
                    }
                    found = Some(run);
                    break;
                }
                found
            }
            Affinity::Before => {
                let mut found = None;
                let next = self
                    .provenance
                    .partition_point(|run| run.rendered.start < rendered);
                for run in self.provenance.iter().skip(next) {
                    if run.rendered.start != rendered {
                        break;
                    }
                    if run.kind == Kind::Hidden && run.rendered.is_empty() {
                        continue;
                    }
                    if run.kind == Kind::Appearance || run.kind == Kind::Decoration {
                        break;
                    }
                    found = Some(run);
                    break;
                }
                found
            }
        }?;
        if !run.kind.has_source() || run.kind == provenance::Kind::Hidden {
            return None;
        }
        document.position(
            base + run.boundary(rendered, affinity == crate::document::Affinity::After),
            affinity,
        )
    }
    /// Indexes the rendered rows in one pass over the text: each row's
    /// place, the rows without escapes, and the link hits, each link or
    /// anchor face matched to the next entry of [`RenderOutput::drawn`] of
    /// its kind. A continuation face goes on the link drawn last, or in a
    /// table row the link its cell drew last. A face on a row that shows no
    /// source line takes its entry but makes no hit. Run it after the rows
    /// are final (a title row prepended); until then the index describes
    /// the rows before.
    pub(crate) fn index_rows(&mut self) {
        // Appearance belongs to these exact final rows; title prepending,
        // wrapping or a mode change invalidates all previous character ranges.
        self.row_face_spans.clear();
        self.row_face_rows.clear();
        self.row_action_spans.clear();
        self.row_action_rows.clear();
        let link = faces::LINK.ansi.as_bytes();
        let continuation = faces::link_continuation().as_bytes();
        let anchor = ORG_ANCHOR_STYLE.ansi.as_bytes();
        let border = faces::ORG_TABLE_BORDER.ansi.as_bytes();
        let Self {
            text,
            source_first_lines,
            source_lines,
            drawn,
            index,
            provenance: source_positions,
            ..
        } = self;
        let RowIndex {
            rows,
            plain,
            plain_rows,
            plain_segments,
            links,
            wide_link_glyphs,
            cell_links,
            position_runs,
            source_order,
            visible_boundaries,
            visible_copies,
            visible_replacements,
        } = index;
        source_order.clear();
        if source_positions.iter().any(|run| !run.kind.has_source())
            || source_positions
                .windows(2)
                .any(|runs| runs[0].source.end > runs[1].source.end)
        {
            source_order.extend(
                (0..source_positions.len())
                    .filter(|index| source_positions[*index].kind.has_source()),
            );
            source_order.sort_unstable_by_key(|index| {
                let run = &source_positions[*index];
                (run.source.end, run.rendered.end, run.rendered.start)
            });
        }
        rows.clear();
        position_runs.clear();
        plain.clear();
        plain_rows.clear();
        plain_segments.clear();
        links.clear();
        wide_link_glyphs.clear();
        cell_links.clear();
        plain.reserve(text.len());
        let bytes = text.as_bytes();
        let mapped = |row: usize| {
            source_first_lines.get(row).copied().flatten().is_some()
                && source_lines.get(row).copied().flatten().is_some()
        };
        let mut next_link = 0;
        let mut next_anchor = 0;
        let mut take = |anchor: bool| {
            let next = if anchor {
                &mut next_anchor
            } else {
                &mut next_link
            };
            while drawn.get(*next).is_some_and(|entry| entry.anchor != anchor) {
                *next += 1;
            }
            let entry = drawn.get(*next).copied();
            *next += 1;
            entry
        };
        let mut active: Option<Drawn> = None;
        let mut last_link: Option<Drawn> = None;
        let mut start: Option<usize> = None;
        let mut plain_link_start = 0;
        let mut columns = GlyphColumns::new(0);
        let mut last_link_glyph = false;
        let mut row = 0;
        let mut row_start = 0;
        let mut plain_row_start = 0;
        let mut plain_from = 0;
        let mut borders = 0;
        // The source line of the table row whose cells `cell_links` holds.
        let mut cell_line = None;
        let mut at = 0;
        while at < bytes.len() {
            match bytes[at] {
                b'\n' => {
                    if plain_from < at {
                        plain_segments.push((plain_from, at, plain.len()));
                    }
                    provenance::index_segment(
                        position_runs,
                        source_positions,
                        plain_from..at,
                        plain.len(),
                    );
                    plain.push_str(&text[plain_from..at]);
                    plain_from = at + 1;
                    if let (Some(target), Some(from)) = (active, start) {
                        if columns.column() > from {
                            links.push(RowLink {
                                row,
                                start: from,
                                end: columns.column(),
                                plain: (plain_link_start, plain.len() - plain_row_start),
                                drawn: target,
                            });
                        }
                    }
                    rows.push((row_start, at));
                    plain_rows.push((plain_row_start, plain.len()));
                    row += 1;
                    row_start = at + 1;
                    plain_row_start = plain.len();
                    columns = GlyphColumns::new(0);
                    last_link_glyph = false;
                    borders = 0;
                    start = active.map(|_| 0);
                    plain_link_start = 0;
                    at += 1;
                }
                0x1b => {
                    if plain_from < at {
                        plain_segments.push((plain_from, at, plain.len()));
                    }
                    provenance::index_segment(
                        position_runs,
                        source_positions,
                        plain_from..at,
                        plain.len(),
                    );
                    plain.push_str(&text[plain_from..at]);
                    // An escape ends at its row's end at the latest.
                    let end = ov_text::escape_end(bytes, at);
                    let end = memchr::memchr(b'\n', &bytes[at..end]).map_or(end, |nl| at + nl);
                    let sequence = &bytes[at..end];
                    if sequence == border {
                        borders += 1;
                        if borders == 1 {
                            let line = source_first_lines.get(row).copied().flatten();
                            if cell_line != line {
                                cell_line = line;
                                cell_links.clear();
                            }
                        }
                    } else if sequence == link {
                        active = take(false).filter(|entry| entry.owned.is_some() || mapped(row));
                        if borders > 0 {
                            let cell = borders - 1;
                            if cell_links.len() <= cell {
                                cell_links.resize(cell + 1, None);
                            }
                            cell_links[cell] = active;
                        } else {
                            last_link = active;
                        }
                        start = active.map(|_| columns.column());
                        plain_link_start = plain.len() - plain_row_start;
                    } else if sequence == continuation {
                        active = if borders > 0 {
                            cell_links.get(borders - 1).copied().flatten()
                        } else {
                            last_link
                        };
                        start = active.map(|_| columns.column());
                        plain_link_start = plain.len() - plain_row_start;
                    } else if sequence == anchor {
                        active = take(true).filter(|_| mapped(row));
                        start = active.map(|_| columns.column());
                        plain_link_start = plain.len() - plain_row_start;
                    } else if sequence == b"\x1b[0m" {
                        if let (Some(target), Some(from)) = (active.take(), start.take()) {
                            if columns.column() > from {
                                links.push(RowLink {
                                    row,
                                    start: from,
                                    end: columns.column(),
                                    plain: (plain_link_start, plain.len() - plain_row_start),
                                    drawn: target,
                                });
                            }
                        }
                    }
                    plain_from = end;
                    at = end;
                }
                b'\t' => {
                    columns.tab(usize::MAX);
                    last_link_glyph = false;
                    at += 1;
                }
                byte if (b' '..=b'~').contains(&byte) && columns.allows_ascii_run() => {
                    let len = bytes[at..]
                        .iter()
                        .take_while(|byte| (b' '..=b'~').contains(*byte))
                        .count();
                    columns.ascii_run(len, bytes[at + len - 1]);
                    last_link_glyph = active.is_some();
                    at += len;
                }
                _ => {
                    let ch = text[at..].chars().next().unwrap_or(' ');
                    let before = columns.column();
                    match columns.push(ch) {
                        GlyphAdvance::Cell { start, width } => {
                            last_link_glyph = active.is_some();
                            if width == 2 && last_link_glyph {
                                wide_link_glyphs.push((row, start));
                            }
                        }
                        GlyphAdvance::Append {
                            start: lead,
                            widened: true,
                        } => {
                            if last_link_glyph {
                                wide_link_glyphs.push((row, lead));
                                if let Some(previous) = links
                                    .last_mut()
                                    .filter(|link| link.row == row && link.end == before)
                                {
                                    previous.end = columns.column();
                                }
                            }
                            // A style or link opening inside the existing glyph
                            // cannot own a new cell of that glyph.
                            if start == Some(before) {
                                start = active.map(|_| columns.column());
                            }
                        }
                        GlyphAdvance::Append { .. } | GlyphAdvance::Ignore => {}
                    }
                    at += ch.len_utf8();
                }
            }
        }
        if row_start < bytes.len() {
            if plain_from < text.len() {
                plain_segments.push((plain_from, text.len(), plain.len()));
            }
            provenance::index_segment(
                position_runs,
                source_positions,
                plain_from..text.len(),
                plain.len(),
            );
            plain.push_str(&text[plain_from..]);
            if let (Some(target), Some(from)) = (active, start) {
                if columns.column() > from {
                    links.push(RowLink {
                        row,
                        start: from,
                        end: columns.column(),
                        plain: (plain_link_start, plain.len() - plain_row_start),
                        drawn: target,
                    });
                }
            }
            rows.push((row_start, bytes.len()));
            plain_rows.push((plain_row_start, plain.len()));
        }
        visible_boundaries.clear();
        visible_copies.clear();
        visible_replacements.clear();
        // Plain producer spans exclude control escapes and row separators.
        // Empty copied original runs are the explicit preserved blank proofs.
        let runs = position_runs
            .iter()
            .enumerate()
            .map(|(index, run)| (index * 2, run))
            .chain(
                source_positions
                    .iter()
                    .enumerate()
                    .filter(|(_, run)| {
                        run.kind == provenance::Kind::Copied
                            && run.rendered.is_empty()
                            && run.source.is_empty()
                    })
                    .map(|(index, run)| (index * 2 + 1, run)),
            );
        for (index, run) in runs {
            if !run.kind.has_source() || run.kind == provenance::Kind::Hidden {
                continue;
            }
            visible_boundaries.push(index * 2);
            visible_boundaries.push(index * 2 + 1);
            if run.kind == provenance::Kind::Copied {
                visible_copies.push((index, index));
            } else if run.kind == provenance::Kind::Replacement {
                visible_replacements.push(index);
            }
        }
        let run = |encoded: usize| {
            if encoded.is_multiple_of(2) {
                &position_runs[encoded / 2]
            } else {
                &source_positions[encoded / 2]
            }
        };
        visible_boundaries.sort_unstable_by_key(|encoded| {
            let run = run(*encoded / 2);
            (
                if encoded.is_multiple_of(2) {
                    run.source.start
                } else {
                    run.source.end
                },
                *encoded % 2,
            )
        });
        visible_copies.sort_unstable_by_key(|(index, _)| run(*index).source.start);
        visible_replacements.sort_unstable_by_key(|index| run(*index).source.end);
        let mut longest = None;
        for (index, prefix) in visible_copies.iter_mut() {
            let previous = longest.unwrap_or(*index);
            let next = if run(*index).source.end >= run(previous).source.end {
                *index
            } else {
                previous
            };
            *prefix = next;
            longest = Some(next);
        }
        // Keep the additive query prototype out of production until the old
        // correspondence maps are removed and aggregate preparation cost passes.
        #[cfg(test)]
        {
            self.conversion_layout.index_positions(
                &self.index.plain_segments,
                &self.index.rows,
                self.text.len(),
            );
            self.recipe_source_complete = self.map_revision.as_ref().is_some_and(|(_, base)| {
                self.conversion_layout
                    .covers_source_rows(&self.provenance, *base)
            });
            self.recipe_index_layout = self.map_revision.as_ref().map(|_| self.map_layout);
        }
    }

    /// Map immutable prepared-text appearance through existing copied output
    /// runs after final row indexing. Styling grants no source authority and
    /// never changes text, correspondence, synthetic chrome or hidden bytes.
    pub(crate) fn prepare_source_appearance(
        &mut self,
        document: &crate::document::OutlineDocument,
        base: usize,
    ) {
        self.prepare_action_hover(document, base);
        self.row_face_spans.clear();
        self.row_face_rows.clear();
        let faces = document.appearance();
        if faces.is_empty()
            || !self
                .map_revision
                .as_ref()
                .is_some_and(|(revision, map_base)| {
                    *revision == document.revision() && *map_base == base
                })
        {
            return;
        }
        let plain = &self.index.plain;
        for &(row_start, row_end) in &self.index.plain_rows {
            let first = self.row_face_spans.len();
            let mut character_byte = row_start;
            let mut characters = 0;
            let first_run = self
                .index
                .position_runs
                .partition_point(|run| run.rendered.end <= row_start);
            for run in self.index.position_runs[first_run..]
                .iter()
                .take_while(|run| run.rendered.start < row_end)
            {
                if run.kind != provenance::Kind::Copied {
                    continue;
                }
                let from = run.rendered.start.max(row_start);
                let to = run.rendered.end.min(row_end);
                let source_start = base + run.source.start + from - run.rendered.start;
                let source_end = base + run.source.start + to - run.rendered.start;
                let first_face = faces.partition_point(|face| face.end <= source_start);
                for face in faces[first_face..]
                    .iter()
                    .take_while(|face| face.start < source_end)
                {
                    let start = from + face.start.max(source_start) - source_start;
                    let end = from + face.end.min(source_end) - source_start;
                    if start >= end {
                        continue;
                    }
                    characters += plain[character_byte..start].chars().count();
                    let count = plain[start..end].chars().count();
                    self.row_face_spans.push(RowFace {
                        background: face.background,
                        start: characters,
                        end: characters + count,
                        face: face.face,
                    });
                    character_byte = end;
                    characters += count;
                }
            }
            self.row_face_rows.push(first..self.row_face_spans.len());
        }
    }

    /// Only copied producer ranges can expose an interactive hover. Hidden
    /// markup, generated padding and replacements never gain a mouse target.
    fn prepare_action_hover(&mut self, document: &crate::document::OutlineDocument, base: usize) {
        self.row_action_spans.clear();
        self.row_action_rows.clear();
        let actions = &document.actions().spans;
        if actions.is_empty()
            || !self
                .map_revision
                .as_ref()
                .is_some_and(|(revision, map_base)| {
                    *revision == document.revision() && *map_base == base
                })
        {
            return;
        }
        for &(row_start, row_end) in &self.index.plain_rows {
            let first = self.row_action_spans.len();
            let mut column_byte = row_start;
            let mut columns = 0;
            let first_run = self
                .index
                .position_runs
                .partition_point(|run| run.rendered.end <= row_start);
            for run in self.index.position_runs[first_run..]
                .iter()
                .take_while(|run| run.rendered.start < row_end)
            {
                if run.kind != provenance::Kind::Copied {
                    continue;
                }
                let from = run.rendered.start.max(row_start);
                let to = run.rendered.end.min(row_end);
                let source_start = base + run.source.start + from - run.rendered.start;
                let source_end = base + run.source.start + to - run.rendered.start;
                let first_action = actions.partition_point(|action| action.end <= source_start);
                for action in actions[first_action..]
                    .iter()
                    .take_while(|action| action.start < source_end)
                {
                    let start = from + action.start.max(source_start) - source_start;
                    let end = from + action.end.min(source_end) - source_start;
                    if start < end {
                        columns += UnicodeWidthStr::width(&self.index.plain[column_byte..start]);
                        let left = columns;
                        let right = left + UnicodeWidthStr::width(&self.index.plain[start..end]);
                        column_byte = end;
                        columns = right;
                        if left < right {
                            self.row_action_spans.push(RowAction {
                                start: left,
                                end: right,
                                id: action.id,
                                hover: action.hover,
                            });
                        }
                    }
                }
            }
            self.row_action_rows
                .push(first..self.row_action_spans.len());
        }
    }

    /// Cached terminal columns, not character or byte offsets.
    pub(crate) fn row_actions(&self, row: usize) -> &[RowAction] {
        self.row_action_rows
            .get(row)
            .map_or(&[], |range| &self.row_action_spans[range.clone()])
    }
    pub(crate) fn action_hover_at(&self, row: usize, column: usize) -> Option<(usize, usize)> {
        self.row_actions(row)
            .iter()
            .find(|action| action.hover && action.start <= column && column < action.end)
            .map(|action| (action.start, action.end))
    }

    /// Cached appearance annotations for one row; painting does no parsing.
    pub(crate) fn row_faces(&self, row: usize) -> &[RowFace] {
        self.row_face_rows
            .get(row)
            .map_or(&[][..], |range| &self.row_face_spans[range.clone()])
    }

    /// The number of rows [`RenderOutput::index_rows`] found.
    pub(crate) fn row_count(&self) -> usize {
        self.index.rows.len()
    }

    /// Row `row` as drawn, with its escapes; empty past the end.
    pub(crate) fn row(&self, row: usize) -> &str {
        self.index
            .rows
            .get(row)
            .map_or("", |(start, end)| &self.text[*start..*end])
    }

    /// Row `row` without its escapes, as search matches it; empty past the
    /// end.
    pub(crate) fn plain_row(&self, row: usize) -> &str {
        self.index
            .plain_rows
            .get(row)
            .map_or("", |(start, end)| &self.index.plain[*start..*end])
    }

    /// Every row without its escapes, in order.
    pub(crate) fn plain_rows(&self) -> impl ExactSizeIterator<Item = &str> + Clone + '_ {
        self.index
            .plain_rows
            .iter()
            .map(|(start, end)| &self.index.plain[*start..*end])
    }

    /// The link hits, in row order.
    #[cfg(test)]
    pub(crate) fn links(&self) -> &[RowLink] {
        &self.index.links
    }

    /// The link hits on `row`.
    pub(crate) fn links_on(&self, row: usize) -> &[RowLink] {
        let links = &self.index.links;
        let first = links.partition_point(|link| link.row < row);
        let last = first + links[first..].partition_point(|link| link.row == row);
        &links[first..last]
    }

    /// Link eligibility uses the same glyph leads as painting. A clipped
    /// wide glyph is erased by Canvas, so neither half remains a target.
    pub(crate) fn link_in_columns(
        &self,
        row: usize,
        column: usize,
        visible: std::ops::Range<usize>,
    ) -> Option<&RowLink> {
        let wide = &self.index.wide_link_glyphs;
        if (column.checked_add(1) == Some(visible.end)
            && wide.binary_search(&(row, column)).is_ok())
            || (column == visible.start
                && column
                    .checked_sub(1)
                    .is_some_and(|lead| wide.binary_search(&(row, lead)).is_ok()))
        {
            return None;
        }
        self.links_on(row)
            .iter()
            .find(|hit| column >= hit.start && column < hit.end)
    }

    pub(crate) fn row_contains_line(&self, row: usize, line: usize) -> bool {
        self.source_first_lines
            .get(row)
            .copied()
            .flatten()
            .zip(self.source_lines.get(row).copied().flatten())
            .is_some_and(|(first, last)| first <= line && line <= last)
    }

    pub(crate) fn row_for_line(&self, line: usize) -> Option<usize> {
        (0..self.source_lines.len()).find(|row| self.row_contains_line(*row, line))
    }

    /// The first row whose source ends at or after `line`: the row showing
    /// the line, or the next visible row when the line itself is hidden
    /// (folded, or a drawer line with drawers off). Point keeps its place
    /// with this when the rows around it change.
    pub(crate) fn first_row_at_or_after(&self, line: usize) -> Option<usize> {
        self.source_lines
            .iter()
            .position(|candidate| candidate.is_some_and(|candidate| candidate >= line))
    }
}

#[derive(Clone, Copy)]
pub(crate) struct ParagraphLayout {
    fill_column: usize,
    markdown: bool,
    /// The mode's faces for TODO keywords beyond Org's own.
    keywords: Option<&'static dyn KeywordFaces>,
    /// The session's level numbers and keyword markers.
    headings: HeadingDisplay,
    /// Whether the rows carry the terminal's decorations or only Org's own
    /// characters.
    decorations: Decorations,
}

/// The width of a row that never wraps: no line of text is this wide.
pub(crate) const PLAIN_COLUMNS: usize = 1 << 24;

/// How much the renderer draws besides the text: one option of the one
/// renderer, read by the fused pass and the reference alike.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum Decorations {
    /// Heading bullets, wrap sigils, framed blocks and box-drawing table
    /// borders: what the viewer and `--print` show.
    #[default]
    Terminal,
    /// Only Org's characters, for a reader that pays for every byte
    /// (`--plain`): headings as stars, blocks between their `#+begin_` and
    /// `#+end_` lines with their lines unwrapped, tables with `|`, `-` and
    /// `+`, and no wrap sigils.
    Plain,
}

impl Decorations {
    /// Whether the rows are plain text.
    pub(crate) fn is_plain(self) -> bool {
        self == Self::Plain
    }
}

impl ParagraphLayout {
    /// The layout of a buffer in `mode`: its document's dialect and fill
    /// column, or Org's for a mode without a document.
    pub(crate) fn for_mode(mode: &'static MajorMode) -> Self {
        let columns = FILL_COLUMNS.get().copied().unwrap_or_default();
        let document = mode.document();
        Self {
            fill_column: document.map_or(columns.org, |document| document.fill_column(columns)),
            markdown: document.is_some_and(|document| document.markdown_dialect()),
            keywords: mode.keyword_faces(),
            headings: heading_display(),
            decorations: Decorations::Terminal,
        }
    }

    /// The fill column `mode` gives a buffer that has no override of its own.
    pub(crate) fn default_fill_column(mode: &'static MajorMode) -> usize {
        let columns = FILL_COLUMNS.get().copied().unwrap_or_default();
        mode.document()
            .map_or(columns.org, |document| document.fill_column(columns))
    }

    /// The column paragraphs fill to, before the window's width caps it.
    pub(crate) fn fill_column(self) -> usize {
        self.fill_column
    }

    /// The layout filling paragraphs to `fill_column`.
    pub(crate) fn with_fill_column(self, fill_column: usize) -> Self {
        Self {
            fill_column,
            ..self
        }
    }

    /// The layout of a heading tree's rows (`--tree`, the tree window):
    /// Org headings with no keyword faces or level numbers, drawn with
    /// `decorations`.
    pub(crate) fn for_tree(decorations: Decorations) -> Self {
        Self {
            fill_column: 80,
            markdown: false,
            keywords: None,
            headings: HeadingDisplay::default(),
            decorations,
        }
    }

    /// The layout drawing `decorations`.
    pub(crate) fn with_decorations(self, decorations: Decorations) -> Self {
        Self {
            decorations,
            ..self
        }
    }

    /// The heading display the layout renders with.
    pub(crate) fn headings(self) -> HeadingDisplay {
        self.headings
    }

    /// The layout with the session's heading display now.
    pub(crate) fn with_session_headings(self) -> Self {
        Self {
            headings: heading_display(),
            ..self
        }
    }

    /// Use the same keyword marker presentation in a related view while
    /// retaining that view's other layout choices.
    pub(crate) fn with_keyword_markers(self, keyword_markers: KeywordMarkers) -> Self {
        Self {
            headings: HeadingDisplay {
                keyword_markers,
                ..self.headings
            },
            ..self
        }
    }

    /// The inline markup rules of the layout's dialect.
    pub(crate) fn markup_rules(self) -> MarkupRules {
        if self.markdown {
            MarkupRules::Markdown
        } else {
            MarkupRules::Org
        }
    }

    /// The face of a heading's TODO keyword: the mode's own, else Org's.
    pub(crate) fn keyword_face(self, keyword: &str) -> &'static str {
        self.mode_keyword_face(keyword)
            .unwrap_or_else(|| todo_style(keyword))
    }

    /// The face the mode gives `keyword`, if it has one of its own.
    fn mode_keyword_face(self, keyword: &str) -> Option<&'static str> {
        self.keywords.and_then(|faces| faces.face(keyword))
    }

    /// The columns prose is laid out in: the fill column within what the
    /// window offers, or no limit in plain rows, which never wrap.
    fn width(self, available: usize) -> usize {
        if self.decorations.is_plain() {
            PLAIN_COLUMNS
        } else {
            self.fill_column.min(available)
        }
    }

    /// The columns every row is laid out in: the window's, or no limit in
    /// plain rows.
    fn columns(self, available: usize) -> usize {
        if self.decorations.is_plain() {
            PLAIN_COLUMNS
        } else {
            available
        }
    }

    /// The indent of body text under a heading at `level`: its depth plus
    /// one. Text before the first heading (level zero) and plain rows have
    /// none, as in Emacs's `org-indent-mode`.
    fn body_indent(self, level: usize) -> usize {
        if level == 0 || self.decorations.is_plain() {
            0
        } else {
            level + 1
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct FillColumns {
    pub(crate) org: usize,
    pub(crate) markdown: usize,
}

impl Default for FillColumns {
    fn default() -> Self {
        Self {
            org: 80,
            markdown: 80,
        }
    }
}

pub(crate) static FILL_COLUMNS: OnceLock<FillColumns> = OnceLock::new();

/// The narrowest and widest fill column a buffer's override can take.
pub(crate) const FILL_COLUMN_RANGE: std::ops::RangeInclusive<usize> = 20..=500;

/// How headings show their level, their TODO keyword and, in the heading
/// tree, their Org ID: display settings
/// of the whole session, which the renderer reads through
/// [`ParagraphLayout`]. The defaults are what `--print` shows.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct HeadingDisplay {
    /// The level in faint subscript digits after the bullet (`●₁`).
    pub(crate) level_numbers: bool,
    pub(crate) keyword_markers: KeywordMarkers,
    /// Each heading's Org ID after its title in the heading tree.
    pub(crate) tree_ids: bool,
}

/// Whether a heading's TODO keyword shows its marker (`☐` for TODO, `☑`
/// for DONE; see `TodoKeyword::marker`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum KeywordMarkers {
    /// The keyword alone.
    #[default]
    Off,
    /// The marker, then the keyword.
    Complement,
    /// The marker instead of the keyword.
    Replace,
}

impl KeywordMarkers {
    /// The next mode in the cycle: off, complement, replace, off.
    pub(crate) fn next(self) -> Self {
        match self {
            Self::Off => Self::Complement,
            Self::Complement => Self::Replace,
            Self::Replace => Self::Off,
        }
    }

    /// The mode's name, as the echo area reports it.
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Complement => "beside the keyword",
            Self::Replace => "instead of the keyword",
        }
    }

    /// What a heading shows for `keyword`, whose marker is `marker`: the
    /// marker, the keyword, or both, in that order.
    fn parts<'a>(self, marker: Option<&'static str>, keyword: &'a str) -> [Option<&'a str>; 2] {
        match (self, marker) {
            (Self::Off, _) | (_, None) => [None, Some(keyword)],
            (Self::Complement, marker) => [marker, Some(keyword)],
            (Self::Replace, marker) => [marker, None],
        }
    }
}

impl HeadingDisplay {
    fn encode(self) -> u8 {
        u8::from(self.level_numbers)
            | if self.tree_ids { 8 } else { 0 }
            | match self.keyword_markers {
                KeywordMarkers::Off => 0,
                KeywordMarkers::Complement => 2,
                KeywordMarkers::Replace => 4,
            }
    }

    fn decode(bits: u8) -> Self {
        Self {
            level_numbers: bits & 1 != 0,
            tree_ids: bits & 8 != 0,
            keyword_markers: match bits & 6 {
                2 => KeywordMarkers::Complement,
                4 => KeywordMarkers::Replace,
                _ => KeywordMarkers::Off,
            },
        }
    }
}

/// The session's heading display, as [`HeadingDisplay::encode`] packs it.
/// A buffer renders with the value it read when it was made or last
/// restyled, and restyles when it is fitted to a window after a change.
static HEADING_DISPLAY: AtomicU8 = AtomicU8::new(0);

#[cfg(test)]
thread_local! {
    /// Tests run in parallel threads of one process: a test's change is its
    /// own thread's, so it cannot restyle another test's render.
    static TEST_HEADING_DISPLAY: std::cell::Cell<Option<u8>> =
        const { std::cell::Cell::new(None) };
}

/// The session's heading display.
pub(crate) fn heading_display() -> HeadingDisplay {
    #[cfg(test)]
    if let Some(bits) = TEST_HEADING_DISPLAY.with(std::cell::Cell::get) {
        return HeadingDisplay::decode(bits);
    }
    HeadingDisplay::decode(HEADING_DISPLAY.load(Ordering::Relaxed))
}

/// Changes the session's heading display; buffers restyle when they are
/// next fitted to a window.
pub(crate) fn set_heading_display(display: HeadingDisplay) {
    #[cfg(test)]
    TEST_HEADING_DISPLAY.with(|bits| bits.set(Some(display.encode())));
    #[cfg(not(test))]
    HEADING_DISPLAY.store(display.encode(), Ordering::Relaxed);
}

#[derive(Clone, Copy)]
#[repr(C)]
pub(crate) struct CodeBlockSpan {
    pub(crate) start_row: usize,
    pub(crate) end_row: usize,
    start_byte: usize,
    end_byte: usize,
    indent: usize,
}

impl CodeBlockSpan {
    /// The byte where the block's `#+begin_` line starts.
    pub(crate) fn start_byte(&self) -> usize {
        self.start_byte
    }
}

const _: () = assert!(std::mem::size_of::<CodeBlockSpan>() == 5 * std::mem::size_of::<usize>());

/// The face of a heading's title: its level's, or `org-headline-done`.
pub(crate) fn heading_style(level: usize, done: bool) -> &'static str {
    if done {
        faces::ORG_HEADLINE_DONE.ansi
    } else {
        faces::level(level).ansi
    }
}

pub(crate) fn todo_style(keyword: &str) -> &'static str {
    match keyword {
        "TODO" => faces::ORG_TODO.ansi,
        "DONE" | "CANCELLED" => faces::ORG_DONE.ansi,
        "STARTED" => faces::ORG_TODO_STARTED.ansi,
        "WAITING" => faces::ORG_TODO_WAITING.ansi,
        _ => "",
    }
}

/// `*log*`'s levels, which that buffer declares as TODO keywords.
pub(crate) struct LogLevelFaces;

impl KeywordFaces for LogLevelFaces {
    fn face(&self, keyword: &str) -> Option<&'static str> {
        Some(match keyword {
            "ERROR" => faces::LOG_ERROR.ansi,
            "WARN" => faces::LOG_WARN.ansi,
            "PERF" => faces::LOG_PERF.ansi,
            "INFO" => faces::LOG_INFO.ansi,
            _ => return None,
        })
    }
}

const ORG_COMMENT_COLOR: FaceId = faces::ORG_COMMENT;
const ORG_PRIORITY_COLOR: FaceId = faces::ORG_PRIORITY;
const ORG_TAG_COLOR: FaceId = faces::ORG_TAG;

/// A heading's bullet, one shape family that loses weight with depth; a
/// star in plain rows, where the stars before it give the level.
fn heading_bullet(level: usize, decorations: Decorations) -> &'static str {
    if decorations.is_plain() {
        return "*";
    }
    match level {
        1 => "●",
        2 => "●",
        3 => "○",
        4 => "◦",
        _ => "·",
    }
}

/// Test expectations name a heading bullet by its level: each `{N}` in
/// `template` becomes the bullet of level N, so a glyph change touches
/// no test but the bullet's own.
#[cfg(test)]
pub(crate) fn with_bullets(template: &str) -> String {
    (1..=6).fold(template.to_owned(), |text, level| {
        text.replace(
            &format!("{{{level}}}"),
            heading_bullet(level, Decorations::Terminal),
        )
    })
}

/// Appends `number` in Unicode subscript digits.
fn push_subscript_number(out: &mut String, number: usize) {
    const DIGITS: [char; 10] = ['₀', '₁', '₂', '₃', '₄', '₅', '₆', '₇', '₈', '₉'];
    let text = number.to_string();
    out.extend(text.bytes().map(|digit| DIGITS[usize::from(digit - b'0')]));
}

pub(crate) fn visible_source(source: &str, folded: &Folds, show_drawers: bool) -> OrgStructure {
    visible_source_with_rules(
        source,
        folded,
        show_drawers,
        MarkupRules::Org,
        LiteralView::NONE,
        None,
    )
}

pub(crate) fn visible_source_with_rules(
    source: &str,
    folded: &Folds,
    show_drawers: bool,
    rules: MarkupRules,
    literals: LiteralView<'_>,
    todo: Option<&TodoKeywords>,
) -> OrgStructure {
    let org_rules = rules == MarkupRules::Org;
    let mut config = ParseConfig {
        todo_keywords: todo.map_or_else(
            || TodoKeywords::scan(source).parse_lists(),
            TodoKeywords::parse_lists,
        ),
        ..Default::default()
    };
    if org_rules {
        // `org-use-sub-superscripts '{}`: `x_{1}` is a subscript, `x_1` text.
        config.use_sub_superscript = UseSubSuperscript::Brace;
    }
    let premasked = if org_rules {
        mask_unclosed_markers(source)
    } else {
        mask_literal_markers(source, literals)
    };
    let parse_text = premasked.as_deref().unwrap_or(source);
    let org = config.clone().parse(parse_text);
    let mut mask = None;
    let structure = scan_org(
        &org,
        source,
        folded,
        show_drawers,
        rules,
        literals,
        org_rules.then_some((&mut mask, parse_text)),
    );
    match mask {
        Some(bytes) => match String::from_utf8(bytes) {
            Ok(text) => scan_org(
                &config.parse(text),
                source,
                folded,
                show_drawers,
                rules,
                literals,
                None,
            ),
            Err(_) => structure,
        },
        None => structure,
    }
}

/// The objects, headings and blocks of one parse. `mask`, given on the
/// first pass of Org rules with the text that pass parsed (`source` with its
/// unclosed markers masked, see `mask_unclosed_markers`), receives a copy of
/// that text in which the slashes of italic spans hiding other markup are
/// letters (see `italic_hides_markup`); the caller parses that copy and
/// scans it again.
fn scan_org(
    org: &orgize::Org,
    source: &str,
    folded: &Folds,
    show_drawers: bool,
    rules: MarkupRules,
    literals: LiteralView<'_>,
    mut mask: Option<(&mut Option<Vec<u8>>, &str)>,
) -> OrgStructure {
    let org_rules = rules == MarkupRules::Org;
    let mut entities = Vec::new();
    let mut paragraphs = Vec::new();
    let mut excluded = Vec::new();
    let mut headings = HeadingArena::default();
    #[cfg(test)]
    let mut hidden_headings = Vec::new();
    let mut hidden_metadata = Vec::new();
    let mut inline = Vec::new();
    let mut drawers = Vec::new();
    let mut latex_environments = Vec::new();
    let mut display_math = Vec::new();
    let mut multiline_links = Vec::new();
    let mut blocks = Vec::new();
    let mut centers = Vec::new();
    let mut blank_line = None;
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
            let mut priority_range = 0..0;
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
                        let leading = text.len() - text.trim_start().len();
                        let start = usize::from(range.start()) + leading;
                        priority_range = start..start + text.trim().len();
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
            if !show_drawers && ((headline.level() == 1 && title == "meta") || is_comment) {
                excluded.push((start, end));
                #[cfg(test)]
                hidden_headings.push(start);
                hidden_metadata.push((start, end));
            } else {
                let body_start = || source[start..end].find('\n').map_or(end, |n| start + n + 1);
                let fold = match folded.get(start) {
                    Some(Fold::Subtree) => {
                        excluded.push((body_start(), end));
                        Some(Fold::Subtree)
                    }
                    Some(fold @ (Fold::Body | Fold::Children)) => {
                        // The body runs to the first child heading; a body
                        // fold hides it, a children fold what follows it.
                        let body_end = headline
                            .syntax()
                            .children()
                            .find(|child| child.kind() == SyntaxKind::HEADLINE)
                            .map_or(end, |child| child.text_range().start().into());
                        let body = body_start().min(body_end);
                        let hidden = if fold == Fold::Body {
                            body..body_end
                        } else {
                            body_end..end
                        };
                        // Whitespace belongs to the hidden body too. Only
                        // the marker depends on whether text was hidden.
                        if !hidden.is_empty() {
                            excluded.push((hidden.start, hidden.end));
                        }
                        (!source[hidden].trim().is_empty()).then_some(fold)
                    }
                    // A block's or drawer's fold never sits on a heading line.
                    Some(Fold::Block | Fold::Drawer) | None => None,
                };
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
                    priority_start: priority_range.start,
                    priority_len: priority_range
                        .len()
                        .try_into()
                        .expect("single-character priority cookie"),
                    fold,
                });
            }
        }
        if PropertyDrawer::can_cast(node.kind()) || Drawer::can_cast(node.kind()) {
            let range = node.text_range();
            let start = range.start().into();
            let end = range.end().into();
            let opener = source[start..end].lines().next().unwrap_or("").trim();
            drawers.push(DrawerRange {
                start,
                end,
                // Orgize requires whitespace after each property key. A key
                // with an empty value can make the whole PROPERTIES drawer a
                // generic Drawer; its declared name still owns its display face.
                properties: PropertyDrawer::can_cast(node.kind())
                    || opener.eq_ignore_ascii_case(":PROPERTIES:"),
                logbook: opener.eq_ignore_ascii_case(":LOGBOOK:"),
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
        if !show_drawers
            && Keyword::can_cast(node.kind())
            && !node
                .to_string()
                .trim_start()
                .to_ascii_lowercase()
                .starts_with("#+results:")
        {
            let range = node.text_range();
            excluded.push((range.start().into(), range.end().into()));
        }
        if org_rules && node.kind() == SyntaxKind::PARAGRAPH {
            paragraphs.push(node.clone());
        }
        // Org rules: `/…/` is not emphasis (the user removed it from
        // `org-emphasis-alist`), and entities and braced scripts render.
        let org_object = org_rules
            && matches!(
                node.kind(),
                SyntaxKind::ENTITY | SyntaxKind::SUPERSCRIPT | SyntaxKind::SUBSCRIPT
            );
        if node.kind() == SyntaxKind::ITALIC {
            if let Some((mask, parse_text)) = mask.as_mut() {
                let range = node.text_range();
                let (start, end): (usize, usize) = (range.start().into(), range.end().into());
                if italic_hides_markup(source, start, end, &mut blank_line) {
                    let bytes = mask.get_or_insert_with(|| parse_text.as_bytes().to_vec());
                    bytes[start] = b'x';
                    bytes[end - 1] = b'x';
                }
            }
        }
        if org_object
            || matches!(
                node.kind(),
                SyntaxKind::CODE
                    | SyntaxKind::VERBATIM
                    | SyntaxKind::BOLD
                    | SyntaxKind::UNDERLINE
                    | SyntaxKind::STRIKE
                    | SyntaxKind::LINK
                    | SyntaxKind::TARGET
                    | SyntaxKind::RADIO_TARGET
                    | SyntaxKind::TIMESTAMP_ACTIVE
                    | SyntaxKind::TIMESTAMP_INACTIVE
                    | SyntaxKind::LATEX_FRAGMENT
            )
            || (!org_rules && node.kind() == SyntaxKind::ITALIC)
        {
            if let Some(entity) = Entity::cast(node.clone()) {
                if let Some(glyph) = entity_glyph(entity.utf8()) {
                    entities.push((usize::from(node.text_range().start()), glyph));
                } else {
                    continue;
                }
            }
            let range = node.text_range();
            let (start, end): (usize, usize) = (range.start().into(), range.end().into());
            if !source[start..end].contains('\n') {
                inline.push((start, end, node.kind()));
            } else if node.kind() == SyntaxKind::LATEX_FRAGMENT {
                display_math.push((start, end));
            } else if node.kind() == SyntaxKind::LINK {
                multiline_links.push((start, end));
            }
        }
    }
    let folded_lines: Vec<usize> = folded_elements(source, folded)
        .into_iter()
        .map(|(offset, hidden)| {
            excluded.push((hidden.start, hidden.end));
            offset
        })
        .collect();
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
    let mut code_fences = Vec::new();
    if !literals.is_empty() {
        add_literal_spans(
            source,
            literals,
            &mut inline,
            &mut display_math,
            &mut code_fences,
        );
    }
    if org_rules {
        add_backtick_spans(source, &paragraphs, &display_math, &mut inline);
    }
    let mut literal_spans = inline
        .iter()
        .filter(|span| {
            matches!(
                span.2,
                BACKTICK_CODE | LITERAL_CODE | LITERAL_TEXT | LITERAL_ESCAPED
            )
        })
        .peekable();
    multiline_links.retain(|&(start, end)| {
        while literal_spans.peek().is_some_and(|span| span.1 <= start) {
            literal_spans.next();
        }
        !literal_spans
            .peek()
            .is_some_and(|span| span.0 < end && start < span.1)
    });
    entities.sort_unstable_by_key(|(start, _)| *start);
    blocks.sort_unstable_by_key(|block| block.begin);
    centers.sort_unstable_by_key(|block| block.begin);
    OrgStructure {
        excluded,
        blocks,
        centers,
        headings,
        #[cfg(test)]
        hidden_headings,
        hidden_metadata,
        inline,
        drawers,
        folded_lines,
        latex_environments,
        display_math,
        multiline_links,
        entities,
        code_fences,
    }
}

/// The elements `folded` folds apart from headings (plain list items,
/// blocks and drawers) that hide text, sorted, each with what it hides
/// ([`crate::org_scan::fold_hides`]). A heading's fold, which the parse
/// hides, is skipped, and so is an element with nothing to hide. The
/// renderer hides these ranges and draws each one's mark after its first
/// line, and search reveals a match inside one by opening its element.
pub(crate) fn folded_elements(
    source: &str,
    folded: &Folds,
) -> Vec<(usize, std::ops::Range<usize>)> {
    let mut elements = Vec::new();
    if folded.is_empty() {
        return elements;
    }
    for (offset, fold) in folded.iter() {
        if let Some(hidden) = crate::org_scan::fold_hides(source, offset, fold) {
            elements.push((offset, hidden));
        }
    }
    elements.sort_unstable_by_key(|(offset, _)| *offset);
    elements
}

/// The glyph `org-pretty-entities` shows for an entity, from its UTF-8
/// column. Orgize copies Org's `\x2002` escapes literally; decode them.
fn entity_glyph(utf8: &str) -> Option<Box<str>> {
    if utf8.is_empty() {
        return None;
    }
    if !utf8.starts_with("\\x") {
        return Some(utf8.into());
    }
    utf8.split("\\x")
        .filter(|hex| !hex.is_empty())
        .map(|hex| u32::from_str_radix(hex, 16).ok().and_then(char::from_u32))
        .collect::<Option<String>>()
        .map(String::into_boxed_str)
}

/// The shared marker-opening/closer decision; line exclusions remain with the
/// caller. A closer can occur before the second following newline.
fn unclosed_marker_candidate(
    bytes: &[u8],
    at: usize,
    closers: [usize; 2],
    second_newline: usize,
) -> bool {
    let prev_space = at == 0 || bytes[at - 1].is_ascii_whitespace();
    let next_opens = bytes.get(at + 1).is_some_and(|next| {
        !next.is_ascii_whitespace()
            && !(bytes[at] == b'+' && (next.is_ascii_digit() || *next == b'+'))
    });
    let [nearest, next] = closers;
    let closer = if nearest < at + 2 { next } else { nearest };
    prev_space && next_opens && closer >= second_newline
}

/// Emphasis markers that orgize cannot close, as `x`, so the parse does not
/// search for a closer it will not find. Orgize's `emphasis` tries each
/// later occurrence of the marker up to the second newline, which makes a
/// line of `*a *a *a` (or a paragraph of such lines) take time quadratic in
/// its length. A marker is masked only when it follows whitespace or starts
/// the text (so it can close nothing), is followed by a non-space, and no
/// later occurrence of it up to the second newline follows a non-space,
/// the most that orgize accepts as a closer whatever text surrounds it. Such
/// a marker opens no emphasis in any context, and as it closes none the
/// tree is unchanged. A `*` in column 0 (a possible headline) and a line
/// that starts with `|` or `+` (Org and table.el table rows) are left alone,
/// as is a `+` that starts a timestamp's repeater. Offsets do not change, as
/// in `italic_hides_markup`. One backward pass remembers, per marker, its
/// two nearest closers, so the cost is linear. `None` when nothing is masked.
fn mask_unclosed_markers(source: &str) -> Option<String> {
    const NEWLINE: u8 = 7;
    // One more than the marker's index, `NEWLINE` for a newline, else 0.
    const CLASS: [u8; 256] = {
        let mut class = [0; 256];
        class[b'*' as usize] = 1;
        class[b'+' as usize] = 2;
        class[b'/' as usize] = 3;
        class[b'_' as usize] = 4;
        class[b'=' as usize] = 5;
        class[b'~' as usize] = 6;
        class[b'\n' as usize] = NEWLINE;
        class
    };
    let bytes = source.as_bytes();
    let mut masked: Option<Vec<u8>> = None;
    // Nearest two closer candidates after the current byte, per marker,
    // and nearest two newlines; `usize::MAX` for none.
    let mut closers = [[usize::MAX; 2]; 6];
    let mut newlines = [usize::MAX; 2];
    // Markers of the line being read that have no closer, which are masked
    // unless the line turns out to be a table row: its first characters are
    // read last.
    let mut unclosed: Vec<usize> = Vec::new();
    let mut end = bytes.len();
    loop {
        let at = bytes[..end]
            .iter()
            .rposition(|byte| CLASS[usize::from(*byte)] != 0);
        // The start of the line the pending markers are on: just after the
        // newline found, or the beginning of the text.
        let line_start = at.filter(|at| bytes[*at] == b'\n').map_or(0, |at| at + 1);
        if at.is_none_or(|at| bytes[at] == b'\n') && !unclosed.is_empty() {
            let first = bytes[line_start..]
                .iter()
                .find(|byte| !byte.is_ascii_whitespace());
            if !matches!(first, Some(b'|' | b'+')) {
                for marker in &unclosed {
                    // A star in column 0 may head a headline.
                    if *marker > line_start || bytes[*marker] != b'*' {
                        masked.get_or_insert_with(|| bytes.to_vec())[*marker] = b'x';
                    }
                }
            }
            unclosed.clear();
        }
        let Some(at) = at else {
            break;
        };
        end = at;
        let marker = match CLASS[usize::from(bytes[at])] {
            NEWLINE => {
                newlines = [at, newlines[0]];
                continue;
            }
            class => usize::from(class - 1),
        };
        let prev_space = at == 0 || bytes[at - 1].is_ascii_whitespace();
        if unclosed_marker_candidate(bytes, at, closers[marker], newlines[1]) {
            unclosed.push(at);
        }
        if !prev_space {
            closers[marker] = [at, closers[marker][0]];
        }
    }
    // Only ASCII marker bytes were replaced, by an ASCII byte.
    masked.and_then(|bytes| String::from_utf8(bytes).ok())
}

/// Markdown text with the Org emphasis markers inside its literal spans
/// (`/usr/local/`, a code span's `_`) replaced by a letter, for parsing
/// only: orgize then finds no emphasis that starts, ends or is closed by
/// one, and the projection's own markers pair as Markdown paired them.
/// Offsets do not change. `None` when no span holds a marker.
fn mask_literal_markers(source: &str, literals: LiteralView<'_>) -> Option<String> {
    let mut masked: Option<Vec<u8>> = None;
    for span in literals.iter() {
        for at in span.start..span.end.min(source.len()) {
            if matches!(
                source.as_bytes()[at],
                b'*' | b'/' | b'+' | b'=' | b'~' | b'_'
            ) {
                masked.get_or_insert_with(|| source.as_bytes().to_vec())[at] = b'x';
            }
        }
    }
    masked.and_then(|bytes| String::from_utf8(bytes).ok())
}

/// Org rules drop orgize's italics (`/` is not emphasis for the user), but
/// orgize parsed them first, so markup that overlaps an italic span is lost:
/// `/a *b/ c*` has no bold in the tree. Such a span holds an emphasis marker
/// that its paragraph closes after the span. The renderer parses again with
/// the span's two slashes replaced by a letter, which forms no emphasis and
/// gives the other markers the neighbours Emacs sees. Offsets do not change.
///
/// `blank_line` remembers the last search for the paragraph's end as
/// (where it started, where it ended): the first blank line at or after a
/// later span's end is the same one, so the search is not repeated for each
/// span of a long paragraph.
fn italic_hides_markup(
    source: &str,
    start: usize,
    end: usize,
    blank_line: &mut Option<(usize, usize)>,
) -> bool {
    if end - start < 2 {
        return false;
    }
    let bytes = source.as_bytes();
    let inner = &bytes[start + 1..end - 1];
    let paragraph_end = match *blank_line {
        Some((from, found)) if from <= end && found >= end => found,
        _ => {
            let found = source[end..]
                .find("\n\n")
                .map_or(bytes.len(), |at| end + at);
            *blank_line = Some((end, found));
            found
        }
    };
    (*b"*_+=~").into_iter().any(|marker| {
        inner.iter().filter(|byte| **byte == marker).count() % 2 == 1
            && bytes[end..paragraph_end].contains(&marker)
    })
}

/// Add a projection's literal spans to `inline`, which stays sorted. An
/// object that overlaps one is dropped, so its text shows as typed; only
/// emphasis whose markers both lie outside every literal span stays, around
/// it. A link enclosing literals wholly inside its label stays too, with the
/// ordinary label renderer applying those spans. Multi-line math that overlaps
/// one is dropped too.
fn add_literal_spans(
    source: &str,
    literals: LiteralView<'_>,
    inline: &mut Vec<InlineSpan>,
    display_math: &mut Vec<Range>,
    code_fences: &mut Vec<CodeFences>,
) {
    let mut kind = |span: LiteralSpan| match span.kind {
        LiteralKind::Code { open, close } => {
            if open > 0 || close > 0 {
                code_fences.push((span.start, open, close));
            }
            LITERAL_CODE
        }
        LiteralKind::Escaped => LITERAL_ESCAPED,
        LiteralKind::Text | LiteralKind::Line => LITERAL_TEXT,
        LiteralKind::Protected => LITERAL_PROTECTED,
    };
    let overlaps = |start: usize, end: usize| literals.overlaps(start, end);
    inline.retain(|&(start, end, kind)| {
        if matches!(
            kind,
            SyntaxKind::BOLD | SyntaxKind::ITALIC | SyntaxKind::UNDERLINE | SyntaxKind::STRIKE
        ) {
            !overlaps(start, start + 1) && !overlaps(end - 1, end)
        } else if kind == SyntaxKind::LINK {
            bracket_label_range(&source[start..end], start).map_or_else(
                || !overlaps(start, end),
                |(label_start, label_end)| {
                    !overlaps(start, label_start) && !overlaps(label_end, end)
                },
            )
        } else {
            !overlaps(start, end)
        }
    });
    display_math.retain(|&(start, end)| !overlaps(start, end));
    // Both lists are sorted and no kept object starts inside a literal
    // span, so a merge keeps `inline` sorted.
    let objects = std::mem::take(inline);
    inline.reserve(objects.len() + literals.len());
    let mut spans = literals.iter().peekable();
    for object in objects {
        while let Some(span) = spans.next_if(|span| span.start < object.0) {
            inline.push((span.start, span.end, kind(span)));
        }
        inline.push(object);
    }
    inline.extend(spans.map(|span| (span.start, span.end, kind(span))));
}

/// Add the backtick code spans of Org paragraphs and list items, found as
/// `dss/fontify-org-inline-backticks` finds them: a backtick, one or more
/// characters that are neither a backtick nor a newline, and a backtick,
/// starting in the paragraph's own text (not inside another object; a
/// heading, table cell or block is never a paragraph). A span that holds a
/// link or cuts through another object is skipped; objects wholly inside a
/// span are dropped, so its text shows literally. `inline` is sorted and
/// stays sorted.
fn add_backtick_spans(
    source: &str,
    paragraphs: &[orgize::SyntaxNode],
    display_math: &[Range],
    inline: &mut Vec<InlineSpan>,
) {
    let bytes = source.as_bytes();
    let mut found = Vec::new();
    for paragraph in paragraphs {
        let mut consumed = 0;
        for token in paragraph
            .children_with_tokens()
            .filter_map(|child| child.into_token())
            .filter(|token| token.kind() == SyntaxKind::TEXT)
        {
            let end = usize::from(token.text_range().end());
            let mut at = usize::from(token.text_range().start()).max(consumed);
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
                        found.push((open, close + 1));
                        at = close + 1;
                        consumed = at;
                    }
                    _ => at = open + 1,
                }
            }
        }
    }
    if found.is_empty() {
        return;
    }
    let mut dropped = vec![false; inline.len()];
    let mut accepted = Vec::new();
    // Free text shows its backticks as typed.
    let free_text: Vec<Range> = inline
        .iter()
        .filter(|span| span.2 == LITERAL_TEXT)
        .map(|span| (span.0, span.1))
        .collect();
    for (start, end) in found {
        let math = display_math.partition_point(|range| range.1 <= start);
        if display_math.get(math).is_some_and(|range| range.0 < end) {
            continue;
        }
        let text = free_text.partition_point(|range| range.1 <= start);
        if free_text.get(text).is_some_and(|range| range.0 < end) {
            continue;
        }
        let first = inline.partition_point(|span| span.0 < start);
        let inside = first + inline[first..].partition_point(|span| span.0 < end);
        if inline[first..inside]
            .iter()
            .any(|span| span.1 > end || span.2 == SyntaxKind::LINK)
            || source[start..end].contains("[[")
        {
            continue;
        }
        dropped[first..inside].fill(true);
        accepted.push((start, end, BACKTICK_CODE));
    }
    if accepted.is_empty() {
        return;
    }
    let mut index = 0;
    inline.retain(|_| {
        index += 1;
        !dropped[index - 1]
    });
    inline.extend(accepted);
    inline.sort_unstable_by_key(|(start, end, _)| (*start, usize::MAX - *end));
}

pub(crate) fn starts_ascii_ci(text: &str, prefix: &str) -> bool {
    text.get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

pub(crate) fn org_link_close(text: &str) -> Option<usize> {
    let mut close = text.find("]]")?;
    while text.as_bytes().get(close + 2) == Some(&b']') {
        close += 1;
    }
    Some(close)
}

/// Byte length of the bare `http://` or `https://` URL that starts `text`,
/// if one does. The URL ends at whitespace or one of `<>"|\``; trailing
/// sentence punctuation, a closing `*/` and closing brackets without an
/// opening one inside the URL are not part of it (`(see https://x.org/a).`).
pub(crate) fn bare_url_len(text: &str) -> Option<usize> {
    bare_url_len_with_work(text, |_| {})
}

// The observer measures scan work in regressions; normal rendering erases it.
fn bare_url_len_with_work(text: &str, mut visited: impl FnMut(usize)) -> Option<usize> {
    let scheme = if text.starts_with("https://") {
        8
    } else if text.starts_with("http://") {
        7
    } else {
        return None;
    };
    let mut end = text[scheme..]
        .find(|ch: char| {
            visited(ch.len_utf8());
            ch.is_whitespace() || matches!(ch, '<' | '>' | '"' | '|' | '`')
        })
        .map_or(text.len(), |at| scheme + at);
    let mut balances = None;
    loop {
        visited(1);
        let last = text.as_bytes()[end - 1];
        let trim = match last {
            b'/' => {
                visited(1);
                if text.as_bytes().get(end - 2) != Some(&b'*') {
                    break;
                }
                2
            }
            b'.' | b',' | b';' | b':' | b'!' | b'?' | b'\'' | b'*' => 1,
            b')' | b']' | b'}' => {
                // Count once, only if trimming reaches a bracket. Punctuation
                // and */ never change these totals; removed closers do.
                let balance = balances.get_or_insert_with(|| {
                    visited(end);
                    let mut balance = [0isize; 3];
                    for byte in text[..end].bytes() {
                        match byte {
                            b'(' => balance[0] -= 1,
                            b')' => balance[0] += 1,
                            b'[' => balance[1] -= 1,
                            b']' => balance[1] += 1,
                            b'{' => balance[2] -= 1,
                            b'}' => balance[2] += 1,
                            _ => {}
                        }
                    }
                    balance
                });
                let kind = match last {
                    b')' => 0,
                    b']' => 1,
                    _ => 2,
                };
                if balance[kind] <= 0 {
                    break;
                }
                balance[kind] -= 1;
                1
            }
            _ => break,
        };
        end -= trim;
    }
    (end > scheme).then_some(end)
}

fn custom_id_labels(source: &str, structure: &OrgStructure) -> StableHashMap<String, String> {
    let mut labels = StableHashMap::default();
    let mut duplicates = std::collections::HashSet::new();
    for drawer in structure.drawers.iter().filter(|drawer| drawer.properties) {
        let Some(heading) = structure.headings.before(drawer.start) else {
            continue;
        };
        for line in source[drawer.start..drawer.end].lines() {
            let line = line.trim();
            if line
                .get(..11)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case(":custom_id:"))
            {
                let value = &line[11..];
                if !value.chars().next().is_some_and(char::is_whitespace) {
                    continue;
                }
                let id = value.trim();
                if id.is_empty() || duplicates.contains(id) {
                    continue;
                }
                if labels
                    .insert(id.to_owned(), structure.headings.title(heading).to_owned())
                    .is_some()
                {
                    labels.remove(id);
                    duplicates.insert(id.to_owned());
                }
            }
        }
    }
    labels
}

/// The bracket link that starts at or after `from` in `line`, as its byte
/// range, found as the renderer finds links.
fn next_bracket_link(line: &str, from: usize) -> Option<Range> {
    let start = from + line[from..].find("[[")?;
    let end = start + 2 + org_link_close(&line[start + 2..])? + 2;
    Some((start, end))
}

/// Call `found` with the byte range within `line` of each bare URL that
/// prose links. `offset` is the source offset of `line`; `spans` are the
/// document's inline objects, sorted, of which those starting in the line
/// count. This is the one rule for the renderer, which styles the URLs, and
/// the mouse targets, which list them. A URL is not linked inside a bracket
/// link, inside any inline object (code, verbatim, math, a Markdown literal
/// span, an angle link) or across an object's edge; inside the text of
/// emphasis it is.
fn bare_urls(line: &str, offset: usize, spans: &[InlineSpan], mut found: impl FnMut(Range)) {
    let mut spans_here: Option<&[InlineSpan]> = None;
    let mut from = 0;
    let mut link = None;
    let mut link_scanned = false;
    while let Some(relative) = line[from..].find("http") {
        let at = from + relative;
        from = at + 4;
        // Only a line with a candidate pays for the span and link lookups.
        let spans = *spans_here.get_or_insert_with(|| {
            let first = spans.partition_point(|span| span.0 < offset);
            let last = first + spans[first..].partition_point(|span| span.0 < offset + line.len());
            &spans[first..last]
        });
        if !link_scanned {
            link = next_bracket_link(line, 0);
            link_scanned = true;
        }
        while link.is_some_and(|(_, end)| end <= at) {
            link = link.and_then(|(_, end)| next_bracket_link(line, end));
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

pub(crate) fn excluded_overlaps(
    excluded: &[Range],
    cursor: &mut usize,
    start: usize,
    end: usize,
) -> bool {
    while excluded.get(*cursor).is_some_and(|range| range.1 <= start) {
        *cursor += 1;
    }
    excluded
        .get(*cursor)
        .is_some_and(|range| range.0 < end && range.1 > start)
}

#[allow(clippy::too_many_arguments)] // Shared inline inputs and destination correspondence.
fn append_inline_mapped<const RECORD: bool>(
    out: &mut String,
    runs: &mut Vec<provenance::Run>,
    text: &str,
    offset: usize,
    markup: Markup<'_>,
    color: bool,
    labels: &StableHashMap<String, String>,
    parent_style: &str,
    drawn: &mut Vec<Drawn>,
) {
    let first = runs.len();
    let rendered = inline_text_mapped::<RECORD>(
        text,
        offset,
        markup,
        color,
        labels,
        parent_style,
        (drawn, runs),
    );
    let shift = out.len();
    for run in &mut runs[first..] {
        run.rendered.start += shift;
        run.rendered.end += shift;
    }
    out.push_str(&rendered);
}

fn link_labels_mapped<const RECORD: bool>(
    line: &str,
    offset: usize,
    markup: Markup<'_>,
    color: bool,
    labels: &StableHashMap<String, String>,
    drawn: &mut Vec<Drawn>,
    runs: &mut Vec<provenance::Run>,
) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    let mut rest_offset = offset;
    while let Some(start) = rest.find("[[") {
        provenance::copy_if::<RECORD>(&mut out, runs, &rest[..start], rest_offset);
        let after = &rest[start + 2..];
        let Some(end) = org_link_close(after) else {
            provenance::copy_if::<RECORD>(&mut out, runs, &rest[start..], rest_offset + start);
            return out;
        };
        let link = &after[..end];
        if markup.plain {
            // Org's own link: the target kept, and the label when there is one.
            provenance::copy_if::<RECORD>(&mut out, runs, "[[", rest_offset + start);
            match bracket_parts(link) {
                Some((target, raw_label)) if !raw_label.is_empty() => {
                    provenance::copy_if::<RECORD>(&mut out, runs, target, rest_offset + start + 2);
                    provenance::copy_if::<RECORD>(
                        &mut out,
                        runs,
                        "][",
                        rest_offset + start + 2 + target.len(),
                    );
                    let label_offset = rest_offset + start + 4 + target.len();
                    append_inline_mapped::<RECORD>(
                        &mut out,
                        runs,
                        raw_label,
                        label_offset,
                        markup,
                        false,
                        labels,
                        "",
                        drawn,
                    );
                }
                split => provenance::copy_if::<RECORD>(
                    &mut out,
                    runs,
                    split.map_or(link, |(target, _)| target),
                    rest_offset + start + 2,
                ),
            }
            provenance::copy_if::<RECORD>(&mut out, runs, "]]", rest_offset + start + 2 + end);
        } else if let Some((target, raw_label)) = bracket_parts(link) {
            let label = link_label(target, raw_label, labels);
            let label_offset = rest_offset + start + 4 + target.len();
            if color {
                provenance::appearance_if::<RECORD>(&mut out, runs, faces::LINK.ansi);
                let target = bracket_target_range(rest_offset + start, target);
                drawn.push(Drawn::link(target.0, target.1));
            }
            provenance::hidden_if::<RECORD>(
                runs,
                out.len(),
                rest_offset + start..if raw_label.is_empty() {
                    rest_offset + start + 2
                } else {
                    label_offset
                },
            );
            if raw_label.is_empty() {
                let rendered = inline_text(label, label_offset, markup, false, labels, "", drawn);
                provenance::replacement_if::<RECORD>(
                    &mut out,
                    runs,
                    &rendered,
                    rest_offset + start + 2..rest_offset + start + 2 + target.len(),
                );
            } else {
                append_inline_mapped::<RECORD>(
                    &mut out,
                    runs,
                    label,
                    label_offset,
                    markup,
                    false,
                    labels,
                    "",
                    drawn,
                );
            }
            provenance::hidden_if::<RECORD>(
                runs,
                out.len(),
                if raw_label.is_empty() {
                    rest_offset + start + 2 + target.len()
                } else {
                    label_offset + raw_label.len()
                }..rest_offset + start + 2 + end + 2,
            );
            if color {
                provenance::appearance_if::<RECORD>(&mut out, runs, "\x1b[0m");
            }
        } else {
            if color {
                provenance::appearance_if::<RECORD>(&mut out, runs, faces::LINK.ansi);
                let target = bracket_target_range(rest_offset + start, link);
                drawn.push(Drawn::link(target.0, target.1));
            }
            provenance::hidden_if::<RECORD>(
                runs,
                out.len(),
                rest_offset + start..rest_offset + start + 2,
            );
            // A link without a description shows its target, or the heading
            // a `#custom-id` target names.
            let label = link_label(link, "", labels);
            if std::ptr::eq(label.as_ptr(), link.as_ptr()) && label.len() == link.len() {
                provenance::copy_if::<RECORD>(&mut out, runs, label, rest_offset + start + 2);
            } else {
                provenance::replacement_if::<RECORD>(
                    &mut out,
                    runs,
                    label,
                    rest_offset + start + 2..rest_offset + start + 2 + link.len(),
                );
            }
            provenance::hidden_if::<RECORD>(
                runs,
                out.len(),
                rest_offset + start + 2 + end..rest_offset + start + 2 + end + 2,
            );
            if color {
                provenance::appearance_if::<RECORD>(&mut out, runs, "\x1b[0m");
            }
        }
        rest_offset += start + 2 + end + 2;
        rest = &after[end + 2..];
    }
    provenance::copy_if::<RECORD>(&mut out, runs, rest, rest_offset);
    out
}

/// The source bytes of a bracket link's target. Rendering and worker link
/// queries use the same source-span rule, independent of label presentation.
fn bracket_target_range(open: usize, target: &str) -> Range {
    let start = open + 2;
    (start, start + target.len())
}

/// The one description separator used for both painted links and backlink
/// facts; nested closing brackets were already bounded by `org_link_close`.
fn bracket_parts(body: &str) -> Option<(&str, &str)> {
    body.split_once("][")
}

/// The description's source-byte domain, excluding the target and delimiters.
fn bracket_label_range(text: &str, offset: usize) -> Option<Range> {
    let body = text.strip_prefix("[[")?.strip_suffix("]]")?;
    let (target, label) = bracket_parts(body)?;
    let start = offset + target.len() + 4;
    Some((start, start + label.len()))
}

/// A projected literal inside a label protects its text, not its container.
fn projected_label_literal(span: InlineSpan, label: Option<Range>) -> bool {
    matches!(span.2, LITERAL_CODE | LITERAL_ESCAPED | LITERAL_TEXT)
        && label.is_some_and(|(start, end)| start <= span.0 && span.1 <= end)
}

fn inline_style(kind: SyntaxKind) -> &'static str {
    match kind {
        SyntaxKind::CODE | BACKTICK_CODE => faces::ORG_CODE.ansi,
        SyntaxKind::VERBATIM => faces::ORG_VERBATIM.ansi,
        SyntaxKind::BOLD => faces::BOLD.ansi,
        SyntaxKind::ITALIC => faces::ITALIC.ansi,
        SyntaxKind::UNDERLINE => faces::UNDERLINE.ansi,
        SyntaxKind::STRIKE => faces::STRIKE_THROUGH.ansi,
        SyntaxKind::TIMESTAMP_ACTIVE | SyntaxKind::TIMESTAMP_INACTIVE => ORG_DATE_COLOR.ansi,
        SyntaxKind::LATEX_FRAGMENT => ORG_LATEX_COLOR.ansi,
        _ => "",
    }
}

const ORG_TARGET_COLOR: FaceId = faces::ORG_CODEREF;
const ORG_ANCHOR_STYLE: FaceId = faces::ORG_TARGET;
const ORG_ANCHOR_GLYPH: &str = "🏳";

/// An anchor's glyph; `target` is the range of its name in the source.
/// The anchors of the `\label{}` commands in a LaTeX `fragment` at `offset`,
/// which the rendered math leaves out: a glyph each, or in plain rows the
/// label as typed.
fn push_label_anchors_mapped<const RECORD: bool>(
    out: &mut String,
    (fragment, offset): (&str, usize),
    plain: bool,
    color: bool,
    parent: &str,
    drawn: &mut Vec<Drawn>,
    runs: &mut Vec<provenance::Run>,
) {
    for (at, _) in fragment.match_indices("\\label{") {
        let label = &fragment[at..];
        let close = label.find('}');
        if plain {
            provenance::copy_if::<RECORD>(
                out,
                runs,
                &label[..close.map_or(label.len(), |close| close + 1)],
                offset + at,
            );
        } else {
            let name = offset + at + "\\label{".len();
            let end = offset + at + close.unwrap_or(label.len());
            if color {
                provenance::appearance_if::<RECORD>(out, runs, ORG_ANCHOR_STYLE.ansi);
                drawn.push(Drawn::anchor(name, end.max(name)));
            }
            provenance::decoration_if::<RECORD>(out, runs, ORG_ANCHOR_GLYPH);
            if color {
                provenance::appearance_if::<RECORD>(out, runs, "\x1b[0m");
                provenance::appearance_if::<RECORD>(out, runs, parent);
            }
        }
    }
}

/// Render one line's inline markup. `parent_style` is the style the line is
/// drawn in, such as a heading's face, restored after each styled span.
/// A coloured render adds the links and anchors it draws to `drawn`.
fn inline_text(
    line: &str,
    offset: usize,
    markup: Markup<'_>,
    color: bool,
    labels: &StableHashMap<String, String>,
    parent_style: &str,
    drawn: &mut Vec<Drawn>,
) -> String {
    inline_text_mapped::<false>(
        line,
        offset,
        markup,
        color,
        labels,
        parent_style,
        (drawn, &mut Vec::new()),
    )
}

/// The one inline classification used by rendering and immutable link queries.
/// Orgize spans, Markdown literal proofs and the renderer's bracket-link
/// recovery meet here before any presentation-specific formatting.
fn classified_line_spans<'a>(
    line: &str,
    offset: usize,
    spans: &'a [InlineSpan],
) -> Cow<'a, [InlineSpan]> {
    let first = spans.partition_point(|(start, _, _)| *start < offset);
    let last = spans.partition_point(|(start, _, _)| *start < offset + line.len());
    // Borrowed until a rescanned link or math span is added, which most
    // lines never need.
    let mut line_spans: Cow<'_, [InlineSpan]> = Cow::Borrowed(&spans[first..last]);
    let mut search_from = 0;
    while let Some(relative) = line[search_from..].find("[[") {
        let start = search_from + relative;
        let Some(relative_end) = org_link_close(&line[start + 2..]) else {
            break;
        };
        let end = start + 2 + relative_end + 2;
        let label = bracket_label_range(&line[start..end], offset + start);
        if !line_spans.iter().any(|&(span_start, span_end, kind)| {
            matches!(
                kind,
                SyntaxKind::CODE
                    | SyntaxKind::VERBATIM
                    | SyntaxKind::LATEX_FRAGMENT
                    | BACKTICK_CODE
                    | LITERAL_CODE
                    | LITERAL_ESCAPED
                    | LITERAL_TEXT
            ) && span_start < offset + end
                && span_end > offset + start
                && !projected_label_literal((span_start, span_end, kind), label)
        }) {
            line_spans.to_mut().retain(|&span| {
                span.0 >= offset + end
                    || span.1 <= offset + start
                    || projected_label_literal(span, label)
            });
            line_spans
                .to_mut()
                .push((offset + start, offset + end, SyntaxKind::LINK));
        }
        search_from = end;
    }
    // `contains` has a vectorised search that `find` lacks, so most lines
    // stop here.
    if line.contains("http") {
        let mut urls = Vec::new();
        bare_urls(line, offset, &line_spans, |(start, end)| {
            urls.push((offset + start, offset + end, SyntaxKind::LINK));
        });
        if !urls.is_empty() {
            let owned = line_spans.to_mut();
            owned.extend(urls);
            owned.sort_unstable_by_key(|(start, end, _)| (*start, usize::MAX - *end));
        }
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
                    *kind,
                    SyntaxKind::CODE
                        | SyntaxKind::VERBATIM
                        | SyntaxKind::LATEX_FRAGMENT
                        | SyntaxKind::LINK
                        | BACKTICK_CODE
                        | LITERAL_CODE
                        | LITERAL_ESCAPED
                        | LITERAL_TEXT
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
            line_spans.to_mut().push((
                offset + open,
                offset + close + 1,
                SyntaxKind::LATEX_FRAGMENT,
            ));
            index = close + 1;
        }
    }
    if let Cow::Owned(owned) = &mut line_spans {
        owned.sort_unstable_by_key(|(start, end, _)| (*start, usize::MAX - *end));
    }
    line_spans
}

fn inline_text_mapped<const RECORD: bool>(
    line: &str,
    offset: usize,
    markup: Markup<'_>,
    color: bool,
    labels: &StableHashMap<String, String>,
    parent_style: &str,
    output: (&mut Vec<Drawn>, &mut Vec<provenance::Run>),
) -> String {
    let (drawn, runs) = output;
    /// A marker of an Org emphasis or backtick span, in the marker face.
    /// An opening marker follows text in `parent_style`; a closing one
    /// follows the span's own style, which it clears first. `resume` is the
    /// style that follows the marker inside `parent_style`.
    #[allow(clippy::too_many_arguments)] // Marker style and its immutable source correspondence.
    fn push_marker<const RECORD: bool>(
        out: &mut String,
        marker: &str,
        color: bool,
        closing: bool,
        parent_style: &str,
        resume: &str,
        runs: &mut Vec<provenance::Run>,
        source: usize,
    ) {
        if color {
            if closing {
                provenance::appearance_if::<RECORD>(out, runs, "\x1b[0m");
                provenance::appearance_if::<RECORD>(out, runs, parent_style);
            }
            provenance::appearance_if::<RECORD>(out, runs, ORG_MARKER_COLOR.ansi);
        }
        provenance::copy_if::<RECORD>(out, runs, marker, source);
        if color {
            provenance::appearance_if::<RECORD>(out, runs, "\x1b[0m");
            provenance::appearance_if::<RECORD>(out, runs, parent_style);
            provenance::appearance_if::<RECORD>(out, runs, resume);
        }
    }
    /// `markup.spans` holds this line's spans, rescanned links and math included.
    #[allow(clippy::too_many_arguments)] // `inline_text`'s inputs, and the range.
    fn render_range<const RECORD: bool>(
        line: &str,
        base: usize,
        range: std::ops::Range<usize>,
        markup: Markup<'_>,
        color: bool,
        labels: &StableHashMap<String, String>,
        parent_style: &str,
        drawn: &mut Vec<Drawn>,
        runs: &mut Vec<provenance::Run>,
    ) -> String {
        let mut out = String::with_capacity(range.len());
        let mut cursor = range.start;
        let spans = markup.spans;
        // Only the spans that start inside the range can be drawn here, and
        // once one is drawn the spans nested in it are passed by a binary
        // search, so a line's spans are visited about once however deeply
        // they nest.
        let first = spans.partition_point(|(start, _, _)| *start < range.start);
        let last = first + spans[first..].partition_point(|(start, _, _)| *start <= range.end);
        let spans_in_range = &spans[first..last];
        let mut index = 0;
        while let Some((span_start, span_end, kind)) = spans_in_range.get(index) {
            index += 1;
            // Free text is drawn as typed between the spans inside it.
            if *kind == LITERAL_TEXT || *span_start < cursor || *span_end > range.end {
                continue;
            }
            index += spans_in_range[index..].partition_point(|(start, _, _)| start < span_end);
            provenance::copy_if::<RECORD>(
                &mut out,
                runs,
                &line[cursor - base..span_start - base],
                cursor,
            );
            let text = &line[span_start - base..span_end - base];
            if *kind == LITERAL_ESCAPED {
                provenance::copy_if::<RECORD>(&mut out, runs, text, *span_start);
            } else if *kind == LITERAL_CODE {
                let fences = markup.code_fences;
                let (open, close) = fences
                    .get(fences.partition_point(|fence| fence.0 < *span_start))
                    .filter(|fence| fence.0 == *span_start)
                    .map_or((0, 0), |fence| (usize::from(fence.1), usize::from(fence.2)));
                let show_fences = !markup.hide_markers;
                if show_fences && open > 0 {
                    push_marker::<RECORD>(
                        &mut out,
                        &text[..open],
                        color,
                        false,
                        parent_style,
                        "",
                        runs,
                        *span_start,
                    );
                }
                if color {
                    provenance::appearance_if::<RECORD>(&mut out, runs, faces::ORG_CODE.ansi);
                }
                provenance::copy_if::<RECORD>(
                    &mut out,
                    runs,
                    &text[open..text.len() - close],
                    span_start + open,
                );
                if color {
                    provenance::appearance_if::<RECORD>(&mut out, runs, "\x1b[0m");
                    provenance::appearance_if::<RECORD>(&mut out, runs, parent_style);
                }
                if show_fences && close > 0 {
                    push_marker::<RECORD>(
                        &mut out,
                        &text[text.len() - close..],
                        color,
                        false,
                        parent_style,
                        "",
                        runs,
                        span_end - close,
                    );
                }
            } else if *kind == SyntaxKind::LINK
                && !text.starts_with("[[")
                && bare_url_len(text) == Some(text.len())
            {
                // A bare URL shows as typed; other links orgize finds
                // (angle links) keep their plain text.
                if color {
                    provenance::appearance_if::<RECORD>(&mut out, runs, faces::LINK.ansi);
                    drawn.push(Drawn::link(*span_start, *span_end));
                }
                provenance::copy_if::<RECORD>(&mut out, runs, text, *span_start);
                if color {
                    provenance::appearance_if::<RECORD>(&mut out, runs, "\x1b[0m");
                    provenance::appearance_if::<RECORD>(&mut out, runs, parent_style);
                }
            } else if *kind == SyntaxKind::LINK {
                let first = runs.len();
                let label = link_labels_mapped::<RECORD>(
                    text,
                    *span_start,
                    markup,
                    color,
                    labels,
                    drawn,
                    runs,
                );
                let shift = out.len();
                for run in &mut runs[first..] {
                    run.rendered.start += shift;
                    run.rendered.end += shift;
                }
                out.push_str(&label);
                if color {
                    provenance::appearance_if::<RECORD>(&mut out, runs, parent_style);
                }
            } else if matches!(kind, SyntaxKind::TARGET | SyntaxKind::RADIO_TARGET) {
                if markup.plain {
                    provenance::copy_if::<RECORD>(&mut out, runs, text, *span_start);
                } else {
                    // The anchor's name as link following looks it up: the
                    // text after the first `<<`, up to the first `>>`.
                    let name = span_start + 2;
                    let close = text[2..].find(">>").map_or(*span_end, |at| name + at);
                    if color {
                        provenance::appearance_if::<RECORD>(&mut out, runs, ORG_ANCHOR_STYLE.ansi);
                        drawn.push(Drawn::anchor(name, close));
                    }
                    provenance::decoration_if::<RECORD>(&mut out, runs, ORG_ANCHOR_GLYPH);
                    if color {
                        provenance::appearance_if::<RECORD>(&mut out, runs, "\x1b[0m");
                        provenance::appearance_if::<RECORD>(&mut out, runs, parent_style);
                    }
                }
            } else if matches!(
                kind,
                SyntaxKind::TIMESTAMP_ACTIVE | SyntaxKind::TIMESTAMP_INACTIVE
            ) {
                if color {
                    provenance::appearance_if::<RECORD>(&mut out, runs, ORG_DATE_COLOR.ansi);
                }
                provenance::copy_if::<RECORD>(&mut out, runs, text, *span_start);
                if color {
                    provenance::appearance_if::<RECORD>(&mut out, runs, "\x1b[0m");
                    provenance::appearance_if::<RECORD>(&mut out, runs, parent_style);
                }
            } else if *kind == SyntaxKind::LATEX_FRAGMENT {
                if color {
                    provenance::appearance_if::<RECORD>(&mut out, runs, ORG_LATEX_COLOR.ansi);
                }
                provenance::replacement_if::<RECORD>(
                    &mut out,
                    runs,
                    &latex::fragment(text),
                    *span_start..*span_end,
                );
                if color {
                    provenance::appearance_if::<RECORD>(&mut out, runs, "\x1b[0m");
                }
                push_label_anchors_mapped::<RECORD>(
                    &mut out,
                    (text, *span_start),
                    markup.plain,
                    color,
                    "",
                    drawn,
                    runs,
                );
                if color {
                    provenance::appearance_if::<RECORD>(&mut out, runs, parent_style);
                }
            } else if *kind == SyntaxKind::ENTITY {
                // `org-pretty-entities`: `\alpha` and `\alpha{}` show as α.
                let at = markup
                    .entities
                    .partition_point(|(start, _)| start < span_start);
                match markup
                    .entities
                    .get(at)
                    .filter(|(start, _)| start == span_start)
                {
                    Some((_, glyph)) => provenance::replacement_if::<RECORD>(
                        &mut out,
                        runs,
                        glyph,
                        *span_start..*span_end,
                    ),
                    None => provenance::copy_if::<RECORD>(&mut out, runs, text, *span_start),
                }
            } else if matches!(kind, SyntaxKind::SUPERSCRIPT | SyntaxKind::SUBSCRIPT)
                && text.len() >= 3
                && text.as_bytes()[1] == b'{'
                && text.ends_with('}')
            {
                // `^{…}` and `_{…}`: Unicode script characters when every
                // character has one, else the content in a script face.
                let upper = *kind == SyntaxKind::SUPERSCRIPT;
                let inner = span_start + 2..span_end - 1;
                let content = &line[inner.start - base..inner.end - base];
                let inside = spans.partition_point(|(start, _, _)| *start < inner.start);
                let nested = spans[inside..]
                    .iter()
                    .take_while(|(start, _, _)| *start <= inner.end)
                    .any(|(_, end, _)| *end <= inner.end);
                match (!nested)
                    .then(|| latex::org_script(content, upper))
                    .flatten()
                {
                    Some(scripted) => provenance::replacement_if::<RECORD>(
                        &mut out,
                        runs,
                        &scripted,
                        *span_start..*span_end,
                    ),
                    None => {
                        let style = if upper {
                            ORG_SUPERSCRIPT_COLOR
                        } else {
                            ORG_SUBSCRIPT_COLOR
                        };
                        if color {
                            provenance::appearance_if::<RECORD>(&mut out, runs, style.ansi);
                        }
                        let nested_style = format!("{parent_style}{style}");
                        append_range::<RECORD>(
                            &mut out,
                            runs,
                            line,
                            base,
                            inner,
                            markup,
                            color,
                            labels,
                            &nested_style,
                            drawn,
                        );
                        if color {
                            provenance::appearance_if::<RECORD>(&mut out, runs, "\x1b[0m");
                            provenance::appearance_if::<RECORD>(&mut out, runs, parent_style);
                        }
                    }
                }
            } else if matches!(kind, SyntaxKind::SUPERSCRIPT | SyntaxKind::SUBSCRIPT) {
                provenance::copy_if::<RECORD>(&mut out, runs, text, *span_start);
            } else if span_end - span_start >= 2 {
                let style = inline_style(*kind);
                let markers = !markup.hide_markers;
                if markers {
                    push_marker::<RECORD>(
                        &mut out,
                        &text[..1],
                        color,
                        false,
                        parent_style,
                        style,
                        runs,
                        *span_start,
                    );
                } else if color {
                    provenance::appearance_if::<RECORD>(&mut out, runs, style);
                }
                if !markers {
                    provenance::hidden_if::<RECORD>(runs, out.len(), *span_start..*span_start + 1);
                }
                let nested_style = format!("{parent_style}{style}");
                append_range::<RECORD>(
                    &mut out,
                    runs,
                    line,
                    base,
                    span_start + 1..span_end - 1,
                    markup,
                    color,
                    labels,
                    &nested_style,
                    drawn,
                );
                if !markers {
                    provenance::hidden_if::<RECORD>(runs, out.len(), *span_end - 1..*span_end);
                }
                if markers {
                    push_marker::<RECORD>(
                        &mut out,
                        &text[text.len() - 1..],
                        color,
                        true,
                        parent_style,
                        "",
                        runs,
                        span_end - 1,
                    );
                } else if color {
                    provenance::appearance_if::<RECORD>(&mut out, runs, "\x1b[0m");
                    provenance::appearance_if::<RECORD>(&mut out, runs, parent_style);
                }
            }
            cursor = *span_end;
        }
        provenance::copy_if::<RECORD>(
            &mut out,
            runs,
            &line[cursor - base..range.end - base],
            cursor,
        );
        out
    }
    #[allow(clippy::too_many_arguments)] // The same immutable inline inputs plus the destination.
    fn append_range<const RECORD: bool>(
        out: &mut String,
        runs: &mut Vec<provenance::Run>,
        line: &str,
        base: usize,
        range: std::ops::Range<usize>,
        markup: Markup<'_>,
        color: bool,
        labels: &StableHashMap<String, String>,
        parent_style: &str,
        drawn: &mut Vec<Drawn>,
    ) {
        let first = runs.len();
        let text = render_range::<RECORD>(
            line,
            base,
            range,
            markup,
            color,
            labels,
            parent_style,
            drawn,
            runs,
        );
        let shift = out.len();
        for run in &mut runs[first..] {
            run.rendered.start += shift;
            run.rendered.end += shift;
        }
        out.push_str(&text);
    }
    let line_spans = classified_line_spans(line, offset, markup.spans);
    render_range::<RECORD>(
        line,
        offset,
        offset..offset + line.len(),
        Markup {
            spans: &line_spans,
            ..markup
        },
        color,
        labels,
        parent_style,
        drawn,
        runs,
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

/// Multiline link fragments stay attached to their physical source lines.
/// A forward cursor visits each parsed link once; neither targets nor source
/// offsets are rewritten when paragraph reflow joins the displayed labels.
struct MultilineLinks<'a> {
    source: &'a str,
    ranges: &'a [Range],
    cursor: usize,
}

impl MultilineLinks<'_> {
    fn at(&mut self, offset: usize) -> Option<Range> {
        while self
            .ranges
            .get(self.cursor)
            .is_some_and(|range| range.1 <= offset)
        {
            self.cursor += 1;
        }
        self.ranges.get(self.cursor).copied()
    }

    fn render_line<const RECORD: bool>(
        &mut self,
        line: &str,
        offset: usize,
        markup: Markup<'_>,
        color: bool,
        labels: &StableHashMap<String, String>,
        output: (&mut Vec<Drawn>, &mut Vec<provenance::Run>),
    ) -> String {
        let (drawn, runs) = output;
        let end = offset + line.len();
        if self.at(offset).is_none_or(|range| range.0 >= end) {
            return inline_text_mapped::<RECORD>(
                line,
                offset,
                markup,
                color,
                labels,
                "",
                (drawn, runs),
            );
        }
        let mut cursor = offset;
        let mut out = String::new();
        while let Some((start, stop)) = self.at(cursor).filter(|range| range.0 < end) {
            if start > cursor {
                append_inline_mapped::<RECORD>(
                    &mut out,
                    runs,
                    &line[cursor - offset..start - offset],
                    cursor,
                    markup,
                    color,
                    labels,
                    "",
                    drawn,
                );
            }
            let from = cursor.max(start);
            let to = end.min(stop);
            if markup.plain {
                provenance::copy_if::<RECORD>(&mut out, runs, &self.source[from..to], from);
            } else {
                let object = &self.source[start + 2..stop - 2];
                // Only parsed described links can contain a newline.
                let (target, _) = bracket_parts(object).expect("parsed multiline description");
                let label_start = start + target.len() + 4;
                let label_from = from.max(label_start);
                let label_to = to.min(stop - 2);
                if label_from < label_to {
                    let raw_label = &self.source[label_from..label_to];
                    let label = if label_from > label_start
                        && self.source.as_bytes().get(label_from - 1) == Some(&b'\n')
                    {
                        raw_label.trim_start()
                    } else {
                        raw_label
                    };
                    let label_offset = label_from + raw_label.len() - label.len();
                    let label =
                        if matches!(self.source.as_bytes().get(label_to), Some(b'\r' | b'\n')) {
                            label.trim_end()
                        } else {
                            label
                        };
                    if label.is_empty() {
                        cursor = to;
                        if stop > end {
                            break;
                        }
                        continue;
                    }
                    if color {
                        provenance::appearance_if::<RECORD>(&mut out, runs, faces::LINK.ansi);
                        drawn.push(Drawn::link(start + 2, start + 2 + target.len()));
                    }
                    append_inline_mapped::<RECORD>(
                        &mut out,
                        runs,
                        label,
                        label_offset,
                        markup,
                        false,
                        labels,
                        "",
                        drawn,
                    );
                    if color {
                        provenance::appearance_if::<RECORD>(&mut out, runs, "\x1b[0m");
                    }
                }
            }
            cursor = to;
            if stop > end {
                break;
            }
        }
        if cursor < end {
            append_inline_mapped::<RECORD>(
                &mut out,
                runs,
                &line[cursor - offset..],
                cursor,
                markup,
                color,
                labels,
                "",
                drawn,
            );
        }
        out
    }
}

/// Render one line of body text. A LaTeX fragment that spans lines comes from
/// orgize, so it is bounded by its paragraph and never starts inside code or
/// verbatim. It is converted whole on the line where it starts, and
/// `math.resume` is set to its end so the caller skips the lines it covers.
/// Returns the text and whether a display fragment starts here.
fn shift_and_append(out: &mut String, runs: &mut [provenance::Run], first: usize, text: &str) {
    let base = out.len();
    for run in &mut runs[first..] {
        run.rendered.start += base;
        run.rendered.end += base;
    }
    out.push_str(text);
}

#[allow(clippy::too_many_arguments)] // Existing object cursors and shared correspondence sink.
fn org_text_with_display_math_mapped<const RECORD: bool>(
    line: &str,
    offset: usize,
    escaped_prose: bool,
    markup: Markup<'_>,
    color: bool,
    labels: &StableHashMap<String, String>,
    math: &mut DisplayMath<'_>,
    links: &mut MultilineLinks<'_>,
    drawn: &mut Vec<Drawn>,
    runs: &mut Vec<provenance::Run>,
) -> (String, bool) {
    runs.clear();
    let leading = if escaped_prose {
        line.len() - line.trim_start().len()
    } else {
        0
    };
    if escaped_prose && line[leading..].starts_with(crate::document::MARKDOWN_PROSE_ESCAPE) {
        let mut output = String::new();
        provenance::copy_if::<RECORD>(&mut output, runs, &line[..leading], offset);
        let after = leading + crate::document::MARKDOWN_PROSE_ESCAPE.len_utf8();
        provenance::hidden_if::<RECORD>(runs, output.len(), offset + leading..offset + after);
        let first = runs.len();
        let (tail, display) = append_org_text_with_display_math_mapped::<RECORD>(
            &line[after..],
            offset + after,
            markup,
            color,
            labels,
            math,
            links,
            drawn,
            runs,
        );
        shift_and_append(&mut output, runs, first, &tail);
        return (output, display);
    }
    append_org_text_with_display_math_mapped::<RECORD>(
        line, offset, markup, color, labels, math, links, drawn, runs,
    )
}

#[allow(clippy::too_many_arguments)] // Append-only subfragments share the outer fragment sink.
fn append_org_text_with_display_math_mapped<const RECORD: bool>(
    line: &str,
    offset: usize,
    markup: Markup<'_>,
    color: bool,
    labels: &StableHashMap<String, String>,
    math: &mut DisplayMath<'_>,
    links: &mut MultilineLinks<'_>,
    drawn: &mut Vec<Drawn>,
    runs: &mut Vec<provenance::Run>,
) -> (String, bool) {
    if links.ranges.is_empty() && math.ranges.is_empty() {
        return (
            inline_text_mapped::<RECORD>(line, offset, markup, color, labels, "", (drawn, runs)),
            false,
        );
    }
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
            let run_start = runs.len();
            let rendered = links.render_line::<RECORD>(
                &line[cursor - offset..math_start - offset],
                cursor,
                markup,
                color,
                labels,
                (drawn, runs),
            );
            shift_and_append(&mut output, runs, run_start, &rendered);
            let fragment = &math.source[math_start..math_end];
            display |= is_display_fragment(fragment);
            if color {
                provenance::appearance_if::<RECORD>(&mut output, runs, ORG_LATEX_COLOR.ansi);
            }
            provenance::replacement_if::<RECORD>(
                &mut output,
                runs,
                &latex::fragment(fragment),
                math_start..math_end,
            );
            if color {
                provenance::appearance_if::<RECORD>(&mut output, runs, "\x1b[0m");
            }
            push_label_anchors_mapped::<RECORD>(
                &mut output,
                (fragment, math_start),
                markup.plain,
                color,
                "",
                drawn,
                runs,
            );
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
        let run_start = runs.len();
        let rendered = links.render_line::<RECORD>(
            &line[cursor - offset..],
            cursor,
            markup,
            color,
            labels,
            (drawn, runs),
        );
        shift_and_append(&mut output, runs, run_start, &rendered);
    }
    (output, display)
}

/// Update producer correspondence when list presentation replaces a marker or
/// inserts checkbox faces. Escape bytes are decorations, never source bytes.
fn edit_list_output(
    text: &mut String,
    runs: &mut Vec<provenance::Run>,
    range: std::ops::Range<usize>,
    value: &str,
) {
    let removed = range.end - range.start;
    for index in (0..runs.len()).rev() {
        let run = runs[index].clone();
        if run.rendered.end <= range.start && run.rendered.start < range.start {
            continue;
        }
        if run.rendered.start >= range.end {
            runs[index].rendered.start = run.rendered.start - removed + value.len();
            runs[index].rendered.end = run.rendered.end - removed + value.len();
            continue;
        }
        // Marker and checkbox edits only touch copied literal list syntax.
        // Other converter operations retain their independently proved ranges.
        let left_end = range.start.min(run.rendered.end);
        let right_start = range.end.max(run.rendered.start);
        runs.remove(index);
        let mut at = index;
        if run.rendered.start < left_end {
            let rendered = run.rendered.start..left_end;
            runs.insert(
                at,
                provenance::Run {
                    source: run.source_slice(rendered.clone()),
                    rendered,
                    kind: run.kind,
                },
            );
            at += 1;
        }
        if removed > 0 && run.kind == provenance::Kind::Copied {
            let original = run.rendered.start.max(range.start)..run.rendered.end.min(range.end);
            runs.insert(
                at,
                provenance::Run {
                    source: run.source_slice(original),
                    rendered: range.start..range.start + value.len(),
                    kind: provenance::Kind::Replacement,
                },
            );
            at += 1;
        }
        if right_start < run.rendered.end {
            let original = right_start..run.rendered.end;
            let source = run.source_slice(original.clone());
            runs.insert(
                at,
                provenance::Run {
                    source,
                    rendered: original.start - removed + value.len()
                        ..original.end - removed + value.len(),
                    kind: run.kind,
                },
            );
        }
    }
    if removed == 0 && !value.is_empty() {
        let at = runs.partition_point(|run| run.rendered.start < range.start);
        runs.insert(
            at,
            provenance::Run {
                kind: provenance::Kind::Appearance,
                rendered: range.start..range.start + value.len(),
                source: 0..0,
            },
        );
    }
    text.replace_range(range, value);
}

fn prettify_list_bullet(
    text: &mut String,
    color: bool,
    bullets: &[(&str, &str)],
    runs: &mut Vec<provenance::Run>,
) {
    let indent = text.len() - text.trim_start_matches(' ').len();
    let Some(&(marker, bullet)) = bullets
        .iter()
        .find(|(marker, _)| text[indent..].starts_with(marker))
    else {
        return;
    };
    edit_list_output(text, runs, indent..indent + marker.len() - 1, bullet);
    let rest = indent + bullet.len() + 1;
    if color
        && ["[ ]", "[X]", "[-]"]
            .iter()
            .any(|checkbox| text[rest..].starts_with(checkbox))
    {
        edit_list_output(text, runs, rest + 3..rest + 3, "\x1b[0m");
        edit_list_output(text, runs, rest..rest, faces::ORG_CHECKBOX.ansi);
    }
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

/// The indent of a list item's marker and the column its text starts at.
/// In Org a `*` at column 0 starts a heading, never an item.
fn list_marker(line: &str, markdown: bool) -> Option<(usize, usize)> {
    let indent = line.bytes().take_while(|byte| *byte == b' ').count();
    let rest = &line[indent..];
    if rest.starts_with("- ")
        || rest.starts_with("+ ")
        || rest.starts_with("* ") && (markdown || indent > 0)
    {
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

const DRAWER_COLOR: FaceId = faces::ORG_DRAWER;
const PROPERTY_KEY_COLOR: FaceId = faces::ORG_SPECIAL_KEYWORD;
const PROPERTY_VALUE_COLOR: FaceId = faces::ORG_PROPERTY_VALUE;
const LOGBOOK_ENTRY_COLOR: FaceId = faces::ORG_LOGBOOK;
const ORG_DATE_COLOR: FaceId = faces::ORG_DATE;

fn color_dates_into<const MAPPED: bool>(
    text: &str,
    base: &str,
    result: &mut String,
    offset: usize,
    runs: &mut Vec<provenance::Run>,
) {
    color_dates_with_work_into::<MAPPED>(text, base, result, offset, runs, |_| {});
}

// Keep the work observer on the same implementation as production coloring.
fn color_dates_with_work_into<const MAPPED: bool>(
    text: &str,
    base: &str,
    result: &mut String,
    offset: usize,
    runs: &mut Vec<provenance::Run>,
    mut visited: impl FnMut(usize),
) {
    let mut cursor = 0;
    let mut missing_close = [false; 2];
    for (start, ch) in text.char_indices() {
        visited(ch.len_utf8());
        if start < cursor {
            continue;
        }
        let (kind, close) = match ch {
            '[' => (0, ']'),
            '<' => (1, '>'),
            _ => continue,
        };
        if missing_close[kind] {
            continue;
        }
        let Some(bytes) = text.as_bytes().get(start + 1..start + 11) else {
            continue;
        };
        visited(10);
        if !bytes[..4].iter().all(u8::is_ascii_digit)
            || bytes[4] != b'-'
            || !bytes[5..7].iter().all(u8::is_ascii_digit)
            || bytes[7] != b'-'
            || !bytes[8..10].iter().all(u8::is_ascii_digit)
        {
            continue;
        }
        // Successful searches consume their range. A failed search rules out
        // this closer for the whole remaining suffix, including valid prefixes.
        let tail = &text[start + 1..];
        let found = tail.find(close);
        visited(found.map_or(tail.len(), |end| end + 1));
        let Some(end) = found.map(|end| start + end + 2) else {
            missing_close[kind] = true;
            continue;
        };
        provenance::appearance_if::<MAPPED>(result, runs, base);
        provenance::copy_if::<MAPPED>(result, runs, &text[cursor..start], offset + cursor);
        provenance::appearance_if::<MAPPED>(result, runs, ORG_DATE_COLOR.ansi);
        provenance::copy_if::<MAPPED>(result, runs, &text[start..end], offset + start);
        provenance::appearance_if::<MAPPED>(result, runs, "\x1b[0m");
        cursor = end;
    }
    provenance::appearance_if::<MAPPED>(result, runs, base);
    provenance::copy_if::<MAPPED>(result, runs, &text[cursor..], offset + cursor);
    if !base.is_empty() {
        provenance::appearance_if::<MAPPED>(result, runs, "\x1b[0m");
    }
}

/// One drawer value's shared date/link ordering; each renderer supplies its
/// existing link converter rather than copying field or date behavior.
fn render_drawer_value_into<const MAPPED: bool, E>(
    (text, offset): (&str, usize),
    base: &str,
    out: &mut String,
    runs: &mut Vec<provenance::Run>,
    mut link: impl FnMut(&str, usize, &mut String, &mut Vec<provenance::Run>) -> Result<(), E>,
) -> Result<(), E> {
    let mut rest = text;
    while let Some(start) = rest.find("[[") {
        let after = &rest[start + 2..];
        let Some(end) = org_link_close(after) else {
            break;
        };
        color_dates_into::<MAPPED>(
            &rest[..start],
            base,
            out,
            offset + text.len() - rest.len(),
            runs,
        );
        link(
            &rest[start..start + end + 4],
            offset + (text.len() - rest.len()) + start,
            out,
            runs,
        )?;
        rest = &after[end + 2..];
    }
    color_dates_into::<MAPPED>(rest, base, out, offset + text.len() - rest.len(), runs);
    Ok(())
}

fn render_drawer_line<const MAPPED: bool>(
    line: &str,
    offset: usize,
    drawer: DrawerRange,
    color: bool,
    labels: &StableHashMap<String, String>,
    drawn: &mut Vec<Drawn>,
    runs: &mut Vec<provenance::Run>,
) -> String {
    let mut result = String::new();
    let rendered: Result<(), std::convert::Infallible> = render_drawer_line_into::<MAPPED, _>(
        line,
        offset,
        drawer,
        color,
        &mut result,
        runs,
        |value, base, out, runs| {
            render_drawer_value_into::<MAPPED, _>(
                value,
                base,
                out,
                runs,
                |text, offset, out, runs| {
                    let start = out.len();
                    let first = runs.len();
                    out.push_str(&link_labels_mapped::<MAPPED>(
                        text,
                        offset,
                        Markup::new(&[], &[], &[]),
                        true,
                        labels,
                        drawn,
                        runs,
                    ));
                    for run in &mut runs[first..] {
                        run.rendered.start += start;
                        run.rendered.end += start;
                    }
                    Ok(())
                },
            )
        },
    );
    match rendered {
        Ok(()) => result,
        Err(never) => match never {},
    }
}

/// The shared drawer field/face decisions, with value rendering supplied by
/// the existing reference or fused converter and caller-owned output storage.
fn render_drawer_line_into<const MAPPED: bool, E>(
    line: &str,
    offset: usize,
    drawer: DrawerRange,
    color: bool,
    out: &mut String,
    runs: &mut Vec<provenance::Run>,
    mut value: impl FnMut((&str, usize), &str, &mut String, &mut Vec<provenance::Run>) -> Result<(), E>,
) -> Result<(), E> {
    if !color {
        provenance::copy_if::<MAPPED>(out, runs, line, offset);
        return Ok(());
    }
    let trimmed = line.trim_start();
    let leading = line.len() - trimmed.len();
    provenance::copy_if::<MAPPED>(out, runs, &line[..leading], offset);
    if offset == drawer.start || trimmed.eq_ignore_ascii_case(":END:") {
        provenance::appearance_if::<MAPPED>(out, runs, DRAWER_COLOR.ansi);
        provenance::copy_if::<MAPPED>(out, runs, trimmed, offset + leading);
        provenance::appearance_if::<MAPPED>(out, runs, "\x1b[0m");
        return Ok(());
    }
    if drawer.properties {
        if let Some(after_first) = trimmed.strip_prefix(':') {
            if let Some(end) = after_first.find(':') {
                let key_end = end + 2;
                provenance::appearance_if::<MAPPED>(out, runs, PROPERTY_KEY_COLOR.ansi);
                provenance::copy_if::<MAPPED>(out, runs, &trimmed[..key_end], offset + leading);
                provenance::appearance_if::<MAPPED>(out, runs, "\x1b[0m");
                return value(
                    (&trimmed[key_end..], offset + leading + key_end),
                    PROPERTY_VALUE_COLOR.ansi,
                    out,
                    runs,
                );
            }
        }
    }
    if let Some(rest) = trimmed.strip_prefix("CLOCK:") {
        provenance::appearance_if::<MAPPED>(
            out,
            runs,
            if drawer.logbook {
                LOGBOOK_ENTRY_COLOR.ansi
            } else {
                PROPERTY_KEY_COLOR.ansi
            },
        );
        provenance::copy_if::<MAPPED>(out, runs, "CLOCK:", offset + leading);
        provenance::appearance_if::<MAPPED>(out, runs, "\x1b[0m");
        return value(
            (rest, offset + leading + 6),
            if drawer.logbook {
                LOGBOOK_ENTRY_COLOR.ansi
            } else {
                ""
            },
            out,
            runs,
        );
    }
    value(
        (trimmed, offset + leading),
        if drawer.logbook {
            LOGBOOK_ENTRY_COLOR.ansi
        } else {
            ""
        },
        out,
        runs,
    )
}

/// A word of a reflowed line, measured as it is found: its byte offset in
/// the line, its text, its width in columns and whether it holds an escape.
#[derive(Clone, Copy)]
struct Word<'a> {
    /// Whitespace consumed by the iterator immediately before this word.
    separator_start: usize,
    start: usize,
    text: &'a str,
    width: usize,
    styled: bool,
    tabs: bool,
}

impl Word<'_> {
    /// Internal timestamp tabs use the destination row's tab stops.
    fn width_with_tabs(self, column: usize) -> usize {
        let mut pieces = self.text.split('\t');
        let mut end = column + visible_width(pieces.next().unwrap_or_default());
        for piece in pieces {
            end += 8 - end % 8;
            end += visible_width(piece);
        }
        end - column
    }
}

/// Words for reflow: split at whitespace except no-break spaces, which keep
/// their neighbours on one row. Calendar timestamps use the shared grammar
/// and keep their internal whitespace inside the word. The word pass measures
/// each word and the whole line's columns (`columns`, separators included)
/// together; timestamp candidates use grammar lookahead. ASCII bytes are classified without
/// decoding a `char`; a word holding other text is measured as
/// `visible_width` measures it.
fn words(text: &str) -> Words<'_> {
    Words {
        line: text,
        at: 0,
        columns: 0,
    }
}

struct Words<'a> {
    line: &'a str,
    at: usize,
    /// The columns of the line up to `at`, as `visible_width` counts them.
    columns: usize,
}

/// The byte length of the word separator at the start of `text`, or 0.
fn separator_len(text: &str) -> usize {
    match text.as_bytes().first() {
        None => 0,
        Some(byte) if byte.is_ascii() => usize::from(matches!(byte, b'\t'..=b'\r' | b' ')),
        Some(_) => text
            .chars()
            .next()
            .map_or(0, |ch| if is_separator(ch) { ch.len_utf8() } else { 0 }),
    }
}

fn is_separator(ch: char) -> bool {
    ch.is_whitespace() && !matches!(ch, '\u{a0}' | '\u{2007}' | '\u{202f}')
}

impl<'a> Iterator for Words<'a> {
    type Item = Word<'a>;

    fn next(&mut self) -> Option<Word<'a>> {
        let bytes = self.line.as_bytes();
        let separator_start = self.at;
        loop {
            match *bytes.get(self.at)? {
                b' ' => self.columns += 1,
                b'\t' => self.columns += 8 - self.columns % 8,
                b'\n'..=b'\r' => {}
                byte if byte.is_ascii() => break,
                _ => {
                    let len = separator_len(&self.line[self.at..]);
                    if len == 0 {
                        break;
                    }
                    self.columns += UnicodeWidthStr::width(&self.line[self.at..self.at + len]);
                    self.at += len;
                    continue;
                }
            }
            self.at += 1;
        }
        let start = self.at;
        let mut end = start;
        let mut width = 0;
        let mut styled = false;
        let mut ascii = true;
        let mut tabs = false;
        while end < bytes.len() {
            match bytes[end] {
                b'[' | b'<' => {
                    if let Some(stop) = fused::timestamp_end(self.line, end, bytes.len()) {
                        // Keep the same zero-space boundary before a timestamp
                        // attached to visible text, but retain SGR-only prefixes.
                        if width > 0 || !ascii {
                            break;
                        }
                        let timestamp = &self.line[end..stop];
                        tabs = timestamp.contains('\t');
                        styled |= timestamp.contains('\x1b');
                        // Measure the complete word below, including any suffix
                        // and Unicode clusters crossing the extent boundary.
                        ascii = false;
                        end = stop;
                    } else {
                        width += 1;
                        end += 1;
                    }
                }
                b'\t'..=b'\r' | b' ' => break,
                0x1b => {
                    // An SGR escape is zero wide, as `visible_width` skips it.
                    styled = true;
                    end += 1;
                    if bytes.get(end) == Some(&b'[') {
                        while end < bytes.len()
                            && !matches!(bytes[end], b'm' | b'\t'..=b'\r' | b' ')
                        {
                            end += 1;
                        }
                        if bytes.get(end) == Some(&b'm') {
                            end += 1;
                        }
                    }
                }
                0x20..=0x7e => {
                    width += 1;
                    end += 1;
                }
                byte if byte.is_ascii() => end += 1,
                _ => {
                    let rest = &self.line[end..];
                    if separator_len(rest) > 0 {
                        break;
                    }
                    ascii = false;
                    end += rest.chars().next().map_or(1, char::len_utf8);
                }
            }
        }
        let text = &self.line[start..end];
        if !ascii {
            width = visible_width(text);
        }
        let word = Word {
            separator_start,
            start,
            text,
            width,
            styled,
            tabs,
        };
        self.columns += if tabs {
            word.width_with_tabs(self.columns)
        } else {
            width
        };
        self.at = end;
        Some(word)
    }
}

/// Whether this word is an ASCII numbered-list marker, ignoring the SGR
/// sequences that may style its digits or punctuation.
fn is_ascii_numbered_marker(word: Word<'_>) -> bool {
    let bytes = word.text.as_bytes();
    let mut at = 0;
    let mut digits = 0;
    let mut marker = false;
    while let Some(&byte) = bytes.get(at) {
        if byte == 0x1b && bytes.get(at + 1) == Some(&b'[') {
            let Some(end) = bytes[at + 2..].iter().position(|byte| *byte == b'm') else {
                return false;
            };
            at += 2 + end + 1;
        } else if byte.is_ascii_digit() && !marker {
            digits += 1;
            at += 1;
        } else if matches!(byte, b'.' | b')') && digits > 0 && !marker {
            marker = true;
            at += 1;
        } else {
            return false;
        }
    }
    digits > 0 && marker
}

/// The first and last word of `line` by byte offset, found from its two
/// ends without reading its middle; `None` for a line with no word.
fn word_bounds(line: &str) -> Option<(usize, usize)> {
    let trimmed = line.trim_end_matches(is_separator);
    let first = trimmed.len() - trimmed.trim_start_matches(is_separator).len();
    if first == trimmed.len() {
        return None;
    }
    let last = trimmed[first..]
        .char_indices()
        .rev()
        .find(|(_, ch)| is_separator(*ch))
        .map_or(first, |(at, ch)| first + at + ch.len_utf8());
    Some((first, last))
}

fn push_spaces(out: &mut String, count: usize) {
    out.extend(std::iter::repeat_n(' ', count));
}

/// A wrap at an ordinary source space needs no decorative gap after its sigil.
pub(super) fn source_space_supplies_wrap_separator(ch: char, tab_spaces: usize) -> bool {
    ch == ' ' && tab_spaces == 0
}

#[cfg(test)]
fn wrap_line(line: &str, width: usize, preserve: bool) -> Vec<String> {
    let mut rows = WrapRows::default();
    rows.wrap(line, width, preserve, Hang::Marker, false);
    rows.rows().map(str::to_owned).collect()
}

/// How the rows after the first of a wrapped line start.
#[derive(Clone, Copy)]
enum Hang<'a> {
    /// Indented under a list marker the line starts with, else under its
    /// own indent.
    Marker,
    /// Indented to the width of this text: a heading's bullet and keyword.
    Under(&'a str),
    /// Repeating the Markdown quote prefix the line starts with, then
    /// indented under a list marker after it.
    Quote,
}

/// What each row after the first of a wrapped line starts with: `indent`
/// spaces, then `lead` (a repeated quote prefix), then spaces up to `width`
/// columns. All of it is decoration.
struct Continuation<'a> {
    lead: &'a str,
    lead_width: usize,
    indent: usize,
    width: usize,
}

impl<'a> Continuation<'a> {
    fn spaces(width: usize) -> Self {
        Self {
            lead: "",
            lead_width: 0,
            indent: 0,
            width,
        }
    }

    /// The continuation of a line whose text `trimmed`, after `indent`
    /// spaces, starts with Markdown `>` quote markers: the markers again,
    /// then the width of a list marker following them. `None` when the
    /// line has no marker or the repeated markers would take more than half
    /// of `width`.
    fn quote(trimmed: &'a str, indent: usize, width: usize) -> Option<Self> {
        let mut at = 0;
        while trimmed[at..].starts_with('>') {
            at += 1;
            if trimmed[at..].starts_with(' ') {
                at += 1;
            }
        }
        if at == 0 {
            return None;
        }
        let lead = &trimmed[..at];
        let lead_width = visible_width(lead);
        // A quote marker without its space still gets one on the next row.
        let lead_end = indent + lead_width + usize::from(!lead.ends_with(' '));
        let rest = &trimmed[at..];
        let list = if ["- ", "+ ", "* "]
            .iter()
            .any(|bullet| rest.starts_with(bullet))
        {
            2
        } else {
            marker_hang(rest)
        };
        let full = lead_end + list;
        let width = if full <= width / 2 {
            full
        } else if lead_end <= width / 2 {
            lead_end
        } else {
            return None;
        };
        Some(Self {
            lead,
            lead_width,
            indent,
            width,
        })
    }
}

/// The columns rows after the first of a line starting with the list marker
/// in `trimmed` hang by: the marker's width, or none.
fn marker_hang(trimmed: &str) -> usize {
    if ["– ", "➤ ", "• "]
        .iter()
        .any(|marker| trimmed.starts_with(marker))
    {
        return 2;
    }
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
}

/// The rows of a wrapped line, as byte ranges of the text they were written
/// to, each followed there by a newline, with each row's first and last word
/// as byte offsets into the line. A render keeps one and reuses it for every
/// paragraph, so reflowing a document allocates only when a paragraph has
/// more rows than any before it.
#[cfg(test)]
type WrapRows = WrapArena<false>;

#[derive(Default)]
struct WrapArena<const MAPPED: bool> {
    provenance: Vec<provenance::Run>,
    tab_provenance: Vec<provenance::Run>,
    tab_text: String,
    translated: Vec<provenance::Run>,
    fragment_provenance: Vec<provenance::Run>,
    ranges: Vec<(usize, usize)>,
    /// A row holding no word start continues a word broken at the edge and
    /// names that word.
    words: Vec<Option<(usize, usize)>>,
    /// The SGR sequences open at the end of the row being written.
    active_style: String,
    /// The text `wrap` writes to, for callers that restyle each row.
    text: String,
}

impl<const MAPPED: bool> WrapArena<MAPPED> {
    /// Wraps `line` into the arena's own text; `rows` then reads the rows.
    fn wrap(
        &mut self,
        line: &str,
        width: usize,
        preserve: bool,
        hang: Hang<'_>,
        break_words: bool,
    ) {
        let mut text = std::mem::take(&mut self.text);
        text.clear();
        self.wrap_into::<false>(&mut text, line, width, preserve, hang, break_words);
        self.text = text;
    }

    /// The rows of the last `wrap` for test fixtures.
    #[cfg(test)]
    fn rows(&self) -> impl ExactSizeIterator<Item = &str> + '_ {
        self.ranges
            .iter()
            .map(|&(start, end)| &self.text[start..end])
    }

    /// Appends `line` to `out` wrapped to `width` columns, each row ending
    /// in a newline. `hang` says how rows after the first start: by default
    /// under a list marker, else under the width of a text (a heading
    /// passes what precedes its title) or behind a repeated quote prefix.
    /// `break_words` (also implied by [`Hang::Under`]) breaks a word wider than
    /// a row at the edge instead of leaving it to be cut; paragraphs and
    /// list items set it. Paragraph callers may also keep a preceding word
    /// with a following ASCII numbered marker when the whole group fits.
    /// A line that fits is written as it is, whitespace and all.
    fn wrap_into<const KEEP_NUMBERED_MARKERS: bool>(
        &mut self,
        out: &mut String,
        line: &str,
        width: usize,
        preserve: bool,
        hang: Hang<'_>,
        break_words: bool,
    ) {
        self.ranges.clear();
        self.words.clear();
        self.provenance.clear();
        self.active_style.clear();
        // Display width never exceeds byte length (wide glyphs take 3 or 4
        // bytes for 2 columns, marks are 0 wide, SGR escapes only add bytes)
        // except for a tab, which counts up to 8 columns: a line no longer
        // than the row and without a tab fits without being measured.
        let fits = line.len() <= width && !line.bytes().any(|byte| byte == b'\t');
        if preserve || fits || line.trim_start().starts_with('|') {
            self.push_whole(out, line);
            return;
        }
        let start = out.len();
        let indent = line.bytes().take_while(|byte| *byte == b' ').count();
        let trimmed = &line[indent..];
        let break_words = break_words || matches!(hang, Hang::Under(_));
        let continuation = match hang {
            Hang::Under(text) => Continuation::spaces(
                (indent + visible_width(text).saturating_sub(indent)).min(width / 3),
            ),
            Hang::Marker => Continuation::spaces((indent + marker_hang(trimmed)).min(width / 3)),
            Hang::Quote => Continuation::quote(trimmed, indent, width).unwrap_or_else(|| {
                Continuation::spaces((indent + marker_hang(trimmed)).min(width / 3))
            }),
        };
        let prefix = continuation.width;
        out.reserve(line.len() + line.len() / width.max(1) * (prefix + 8) + 8);
        let mut row_start = out.len();
        provenance::copy_if::<MAPPED>(out, &mut self.provenance, &line[..indent], 0);
        // The row's width grows word by word; words hold no whitespace, so
        // their widths add up.
        let mut current_width = indent;
        // Track words, not the row's text: a row continued inside a styled
        // span starts with an escape sequence but holds no word yet.
        let mut row_words: Option<(usize, usize)> = None;
        let mut scan = words(line);
        let mut previous = scan.next();
        let mut current = scan.next();
        let mut following = scan.next();
        while let Some(word) = previous {
            if KEEP_NUMBERED_MARKERS
                && current.is_some_and(is_ascii_numbered_marker)
                && following.is_some_and(|word| !is_ascii_numbered_marker(word))
            {
                let marker = current.unwrap();
                let group_width = word.width.saturating_add(marker.width).saturating_add(1);
                let marker_row_width = current_width
                    .saturating_add(1)
                    .saturating_add(word.width)
                    .saturating_add(1)
                    .saturating_add(marker.width);
                if row_words.is_some()
                    && marker_row_width > width
                    && group_width <= width.saturating_sub(prefix)
                {
                    self.end_row(out, row_start, row_words);
                    row_start = out.len();
                    self.start_continuation(out, &continuation);
                    current_width = prefix;
                    row_words = None;
                }
            }
            let separator = usize::from(word.separator_start < word.start);
            let gap = if row_words.is_some() { separator } else { 0 };
            let mut word_width = word.width;
            if word.tabs {
                word_width = word.width_with_tabs(current_width + gap);
            }
            if let Some(bounds) = row_words {
                if current_width + word_width + gap > width {
                    self.end_row(out, row_start, Some(bounds));
                    row_start = out.len();
                    self.start_continuation(out, &continuation);
                    current_width = prefix;
                    row_words = None;
                    if word.tabs {
                        word_width = word.width_with_tabs(current_width);
                    }
                }
            }
            if break_words && row_words.is_none() && current_width + word_width > width {
                // A word wider than a row (a file path) breaks at the edge.
                self.break_word(
                    out,
                    word,
                    width,
                    &continuation,
                    &mut row_start,
                    &mut current_width,
                );
                row_words = Some((word.start, word.start));
                previous = current;
                current = following;
                following = scan.next();
                continue;
            }
            match &mut row_words {
                Some((_, last)) => {
                    if separator == 0 {
                        // Adjacent timestamp boundaries add no displayed space.
                    } else if MAPPED && word.start > 0 && line.as_bytes()[word.start - 1] == b' ' {
                        provenance::copy(out, &mut self.provenance, " ", word.start - 1);
                    } else if MAPPED && word.separator_start < word.start {
                        provenance::replacement_if::<MAPPED>(
                            out,
                            &mut self.provenance,
                            " ",
                            word.separator_start..word.start,
                        );
                    } else {
                        provenance::decoration_if::<MAPPED>(out, &mut self.provenance, " ");
                    }
                    current_width += separator;
                    *last = word.start;
                }
                None => row_words = Some((word.start, word.start)),
            }
            current_width += word_width;
            provenance::copy_if::<MAPPED>(out, &mut self.provenance, word.text, word.start);
            if word.styled {
                update_active_sgr(&mut self.active_style, word.text);
            }
            previous = current;
            current = following;
            following = scan.next();
        }
        if scan.columns <= width {
            // The whole line fits after all (its escapes made it long): no
            // row broke, since a row is never wider than the line.
            out.truncate(start);
            self.ranges.clear();
            self.words.clear();
            self.provenance.clear();
            self.push_whole(out, line);
        } else if row_words.is_some() {
            self.end_row(out, row_start, row_words);
        } else if self.ranges.is_empty() {
            out.truncate(start);
        }
    }

    /// `line` as one row, unchanged.
    fn push_whole(&mut self, out: &mut String, line: &str) {
        let start = out.len();
        provenance::copy_if::<MAPPED>(out, &mut self.provenance, line, 0);
        self.ranges.push((start, out.len()));
        self.words.push(word_bounds(line));
        provenance::decoration_if::<MAPPED>(out, &mut self.provenance, "\n");
    }

    fn end_row(&mut self, out: &mut String, start: usize, words: Option<(usize, usize)>) {
        if !self.active_style.is_empty() {
            provenance::appearance_if::<MAPPED>(out, &mut self.provenance, "\x1b[0m");
        }
        self.ranges.push((start, out.len()));
        self.words.push(words);
        provenance::decoration_if::<MAPPED>(out, &mut self.provenance, "\n");
    }

    /// A continuation row's start: the hanging indent, then the style still
    /// open from the row before, a link's in its continuation face.
    fn start_continuation(&mut self, out: &mut String, continuation: &Continuation<'_>) {
        if continuation.lead.is_empty() {
            provenance::decoration_spaces_if::<MAPPED>(
                out,
                &mut self.provenance,
                continuation.width,
            );
        } else {
            provenance::decoration_spaces_if::<MAPPED>(
                out,
                &mut self.provenance,
                continuation.indent,
            );
            provenance::decoration_if::<MAPPED>(out, &mut self.provenance, continuation.lead);
            provenance::decoration_spaces_if::<MAPPED>(
                out,
                &mut self.provenance,
                continuation.width - continuation.indent - continuation.lead_width,
            );
        }
        let mut rest = self.active_style.as_str();
        while let Some(at) = rest.find(faces::LINK.ansi) {
            provenance::appearance_if::<MAPPED>(out, &mut self.provenance, &rest[..at]);
            provenance::appearance_if::<MAPPED>(
                out,
                &mut self.provenance,
                faces::link_continuation(),
            );
            rest = &rest[at + faces::LINK.ansi.len()..];
        }
        provenance::appearance_if::<MAPPED>(out, &mut self.provenance, rest);
    }

    /// Appends `word` to the row, ending a row at each `width` columns, so a
    /// word wider than a row still shows all of its characters. Every row
    /// takes at least one glyph beyond its indent, and every row it fills
    /// names it as its word.
    fn break_word(
        &mut self,
        out: &mut String,
        word: Word<'_>,
        width: usize,
        continuation: &Continuation<'_>,
        row_start: &mut usize,
        current_width: &mut usize,
    ) {
        let prefix = continuation.width;
        let bounds = Some((word.start, word.start));
        let mut rest = word.text;
        while let Some(ch) = rest.chars().next() {
            if ch == '\x1b' {
                let end = rest.find('m').map_or(rest.len(), |index| index + 1);
                provenance::copy_if::<MAPPED>(
                    out,
                    &mut self.provenance,
                    &rest[..end],
                    word.start + word.text.len() - rest.len(),
                );
                update_active_sgr(&mut self.active_style, &rest[..end]);
                rest = &rest[end..];
                continue;
            }
            if ch == '\t' {
                let source = word.start + word.text.len() - rest.len();
                let spaces = 8 - *current_width % 8;
                for _ in 0..spaces {
                    if *current_width >= width && *current_width > prefix {
                        self.end_row(out, *row_start, bounds);
                        *row_start = out.len();
                        self.start_continuation(out, continuation);
                        *current_width = prefix;
                    }
                    provenance::replacement_if::<MAPPED>(
                        out,
                        &mut self.provenance,
                        " ",
                        source..source + 1,
                    );
                    *current_width += 1;
                }
                rest = &rest[1..];
                continue;
            }
            let columns = UnicodeWidthChar::width(ch).unwrap_or(0);
            if *current_width + columns > width && *current_width > prefix {
                self.end_row(out, *row_start, bounds);
                *row_start = out.len();
                self.start_continuation(out, continuation);
                *current_width = prefix;
            }
            let source = word.start + word.text.len() - rest.len();
            provenance::copy_if::<MAPPED>(
                out,
                &mut self.provenance,
                &rest[..ch.len_utf8()],
                source,
            );
            *current_width += columns;
            rest = &rest[ch.len_utf8()..];
        }
    }
}

/// Follows the SGR sequences in `text`: a reset clears `active`, any other
/// sequence is added to it. Callers pass only text that holds an escape.
fn update_active_sgr(active: &mut String, text: &str) {
    let bytes = text.as_bytes();
    let mut at = 0;
    while let Some(relative) = bytes[at..].iter().position(|byte| *byte == 0x1b) {
        let start = at + relative;
        if bytes.get(start + 1) != Some(&b'[') {
            at = start + 1;
            continue;
        }
        let Some(len) = bytes[start..].iter().position(|byte| *byte == b'm') else {
            break;
        };
        let code = &text[start..=start + len];
        if code == "\x1b[0m" || code == "\x1b[m" {
            active.clear();
        } else {
            active.push_str(code);
        }
        at = start + len + 1;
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
    expand_tabs_mapped::<false>(row, &mut Vec::new())
}
fn expand_tabs_mapped<'a, const MAPPED: bool>(
    row: &'a str,
    runs: &mut Vec<provenance::Run>,
) -> Cow<'a, str> {
    let has_tabs = row.contains('\t');
    let mut out = String::with_capacity(if has_tabs { row.len() + 8 } else { 0 });
    expand_tabs_in_arena::<MAPPED>(row, runs, &mut out);
    if has_tabs {
        Cow::Owned(out)
    } else {
        Cow::Borrowed(row)
    }
}

fn expand_tabs_in_arena<'a, const MAPPED: bool>(
    row: &'a str,
    runs: &mut Vec<provenance::Run>,
    out: &'a mut String,
) -> &'a str {
    runs.clear();
    if !row.contains('\t') {
        if MAPPED && !row.is_empty() {
            runs.push(provenance::Run {
                kind: provenance::Kind::Copied,
                rendered: 0..row.len(),
                source: 0..row.len(),
            });
        }
        return row;
    }
    out.clear();
    let mut rest = row;
    let mut column = 0;
    while let Some(tab) = rest.find('\t') {
        column += visible_width(&rest[..tab]);
        let source = row.len() - rest.len();
        provenance::copy_if::<MAPPED>(out, runs, &rest[..tab], source);
        let spaces = 8 - column % 8;
        let from = out.len();
        out.extend(std::iter::repeat_n(' ', spaces));
        if MAPPED {
            provenance::push(
                runs,
                provenance::Run {
                    kind: provenance::Kind::Replacement,
                    rendered: from..out.len(),
                    source: source + tab..source + tab + 1,
                },
            );
        }
        column += spaces;
        rest = &rest[tab + 1..];
    }
    provenance::copy_if::<MAPPED>(out, runs, rest, row.len() - rest.len());
    out
}

/// Terminal columns of `text`, skipping SGR escapes. Text between escapes,
/// tabs and other ASCII controls is measured as one string, so emoji joined
/// by ZWJ, keycaps and variation selectors count as the glyph a terminal
/// draws; an all-ASCII stretch counts a column per byte. Controls are zero.
pub(crate) fn visible_width(text: &str) -> usize {
    let bytes = text.as_bytes();
    if let Some(count) = ascii_sgr_width(bytes) {
        return count;
    }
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

/// The width of text that is printable ASCII and complete SGR escapes only
/// (the shape of most rendered rows), in one pass over its bytes; `None`
/// for anything else, which `visible_width` measures in full.
fn ascii_sgr_width(bytes: &[u8]) -> Option<usize> {
    let mut count = 0;
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            0x1b => {
                if bytes.get(index + 1) != Some(&b'[') {
                    return None;
                }
                index += 2;
                while *bytes.get(index)? != b'm' {
                    index += 1;
                }
            }
            0x20..=0x7e => count += 1,
            _ => return None,
        }
        index += 1;
    }
    Some(count)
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

/// Incremental geometry shared by row indexing and cell painting. Escape
/// parsing, styles, clipping and source-boundary admission remain with callers.
#[derive(Clone, Copy)]
pub(crate) struct GlyphColumns {
    origin: usize,
    column: usize,
    previous: char,
    last: Option<GlyphLead>,
}
#[derive(Clone, Copy)]
struct GlyphLead {
    column: usize,
    base: Option<char>,
    width: usize,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GlyphAdvance {
    Cell { start: usize, width: usize },
    Append { start: usize, widened: bool },
    Ignore,
}
impl GlyphColumns {
    pub(crate) fn new(origin: usize) -> Self {
        Self {
            origin,
            column: origin,
            previous: ' ',
            last: None,
        }
    }
    pub(crate) fn column(&self) -> usize {
        self.column
    }
    pub(crate) fn allows_ascii_run(&self) -> bool {
        self.previous != '\u{200d}'
    }
    pub(crate) fn ascii_run(&mut self, len: usize, last: u8) {
        debug_assert!(len > 0 && (b' '..=b'~').contains(&last));
        self.column += len;
        self.last = Some(GlyphLead {
            column: self.column - 1,
            base: Some(char::from(last)),
            width: 1,
        });
        self.previous = ' ';
    }
    pub(crate) fn tab(&mut self, limit: usize) {
        self.column += (8 - (self.column - self.origin) % 8).min(limit.saturating_sub(self.column));
        self.last = None;
    }
    // This shared scalar step sits inside both hot loops. Inlining preserves
    // caller ASCII knowledge and avoids materializing the cursor per call.
    #[inline(always)]
    pub(crate) fn push(&mut self, ch: char) -> GlyphAdvance {
        if dropped_control(ch) {
            return GlyphAdvance::Ignore;
        }
        let width = UnicodeWidthChar::width(ch).unwrap_or(0);
        let joined = continues_glyph(self.previous, ch);
        self.previous = ch;
        if let Some(last) = &mut self.last {
            if width == 0 || joined {
                let widened = ch == '\u{fe0f}'
                    && last.width == 1
                    && last.base.is_some_and(emoji_presentation);
                if widened {
                    last.width = 2;
                    self.column += 1;
                }
                last.base = None;
                return GlyphAdvance::Append {
                    start: last.column,
                    widened,
                };
            }
        }
        if width == 0 {
            return GlyphAdvance::Ignore;
        }
        let start = self.column;
        self.column += width;
        self.last = Some(GlyphLead {
            column: start,
            base: Some(ch),
            width,
        });
        GlyphAdvance::Cell { start, width }
    }
}

/// The controls Canvas discards rather than placing in a cell.
fn dropped_control(ch: char) -> bool {
    matches!(ch, '\0'..='\x1f' | '\x7f'..='\u{9f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

fn emoji_presentation(base: char) -> bool {
    let mut pair = [0; 8];
    let len = base.encode_utf8(&mut pair).len();
    '\u{fe0f}'.encode_utf8(&mut pair[len..]);
    std::str::from_utf8(&pair[..len + 3]).is_ok_and(|pair| pair.width() == 2)
}

/// Whether `ch` joins the glyph before it: a zero-width joiner, a variation
/// selector or an emoji skin-tone modifier.
fn joins_previous(ch: char) -> bool {
    matches!(
        ch,
        '\u{200d}' | '\u{fe0e}' | '\u{fe0f}' | '\u{1f3fb}'..='\u{1f3ff}'
    )
}

/// Whether `ch`, right after `previous`, continues the glyph `previous`
/// belongs to: it joins by itself, or `previous` is a zero-width joiner.
pub(crate) fn continues_glyph(previous: char, ch: char) -> bool {
    joins_previous(ch) || previous == '\u{200d}'
}

/// Byte length of the glyph at the start of `text`: its first character and
/// the characters that join it (`continues_glyph`). Measure it with
/// `UnicodeWidthStr::width`, which counts a selector 16 or a joined emoji
/// sequence as the two columns a terminal draws; `visible_width` counts the
/// same way for whole strings.
pub(crate) fn glyph_len(text: &str) -> usize {
    let mut chars = text.chars();
    let Some(first) = chars.next() else { return 0 };
    let mut len = first.len_utf8();
    let mut previous = first;
    for ch in chars {
        if !continues_glyph(previous, ch) {
            break;
        }
        len += ch.len_utf8();
        previous = ch;
    }
    len
}

#[derive(Clone, Copy)]
pub(super) enum FormattedPlacement {
    Left,
    Centered { frame_width: usize },
}

struct FormattedRecipe<'a> {
    joined: &'a mut conversion::Joined,
    layout: &'a mut conversion::Layout,
    /// Known layout indentation, excluded from canonical fragment identity.
    prefix: usize,
}

type FormattedCorrespondence<'a> = (
    &'a str,
    &'a [provenance::Run],
    &'a mut Vec<provenance::Run>,
    Option<FormattedRecipe<'a>>,
);

/// [`push_formatted_hung`] with rows after the first indented under a list
/// marker, or under `hang_under` when given.
#[allow(clippy::too_many_arguments)] // Shared row inputs and explicit placement policy.
fn push_formatted<const MAPPED: bool, const KEEP_CLASSIFIED: bool>(
    out: &mut String,
    rows: &mut WrapArena<MAPPED>,
    text: &str,
    width: usize,
    preserve: bool,
    color: bool,
    style: &str,
    hang_under: Option<&str>,
    placement: FormattedPlacement,
    correspondence: Option<FormattedCorrespondence<'_>>,
) -> usize {
    let hang = hang_under.map_or(Hang::Marker, Hang::Under);
    push_formatted_hung::<MAPPED, KEEP_CLASSIFIED>(
        out,
        rows,
        text,
        width,
        preserve,
        color,
        style,
        hang,
        placement,
        correspondence,
    )
}

#[allow(clippy::too_many_arguments)] // Shared row inputs and explicit placement policy.
fn push_formatted_hung<const MAPPED: bool, const KEEP_CLASSIFIED: bool>(
    out: &mut String,
    rows: &mut WrapArena<MAPPED>,
    text: &str,
    width: usize,
    preserve: bool,
    color: bool,
    style: &str,
    hang: Hang<'_>,
    placement: FormattedPlacement,
    correspondence: Option<FormattedCorrespondence<'_>>,
) -> usize {
    match placement {
        FormattedPlacement::Left => push_formatted_placement::<MAPPED, KEEP_CLASSIFIED, false>(
            out,
            rows,
            text,
            width,
            preserve,
            color,
            style,
            hang,
            0,
            correspondence,
        ),
        FormattedPlacement::Centered { frame_width } => {
            push_formatted_placement::<MAPPED, KEEP_CLASSIFIED, true>(
                out,
                rows,
                text,
                width,
                preserve,
                color,
                style,
                hang,
                frame_width,
                correspondence,
            )
        }
    }
}

#[allow(clippy::too_many_arguments)] // Fragment-constant placement and tab policies precede row emission.
fn push_formatted_placement<
    const MAPPED: bool,
    const KEEP_CLASSIFIED: bool,
    const CENTERED: bool,
>(
    out: &mut String,
    rows: &mut WrapArena<MAPPED>,
    text: &str,
    width: usize,
    preserve: bool,
    color: bool,
    style: &str,
    hang: Hang<'_>,
    frame_width: usize,
    correspondence: Option<FormattedCorrespondence<'_>>,
) -> usize {
    if MAPPED && text.contains('\t') && !CENTERED {
        push_formatted_with::<MAPPED, true, KEEP_CLASSIFIED, CENTERED>(
            out,
            rows,
            text,
            width,
            preserve,
            color,
            style,
            hang,
            frame_width,
            correspondence,
        )
    } else {
        push_formatted_with::<MAPPED, false, KEEP_CLASSIFIED, CENTERED>(
            out,
            rows,
            text,
            width,
            preserve,
            color,
            style,
            hang,
            frame_width,
            correspondence,
        )
    }
}
#[allow(clippy::too_many_arguments)] // Same heading inputs, policy selected outside its row loop.
fn push_formatted_with<
    const MAPPED: bool,
    const TABS: bool,
    const KEEP_CLASSIFIED: bool,
    const CENTERED: bool,
>(
    out: &mut String,
    rows: &mut WrapArena<MAPPED>,
    text: &str,
    width: usize,
    preserve: bool,
    color: bool,
    style: &str,
    hang: Hang<'_>,
    frame_width: usize,
    mut correspondence: Option<FormattedCorrespondence<'_>>,
) -> usize {
    if !MAPPED {
        correspondence = None;
    }
    if let Some((_, _, _, recipe)) = correspondence.as_mut() {
        if recipe
            .as_ref()
            .is_some_and(|recipe| !recipe.joined.enabled())
        {
            *recipe = None;
        }
    }
    let valid = correspondence
        .as_mut()
        .is_none_or(|(source, proof, _, recipe)| {
            if let Some(recipe) = recipe {
                recipe
                    .joined
                    .admit_fragment(text, proof, source, recipe.prefix)
            } else {
                conversion::Conversion::validates(text, proof, source, 0)
            }
        });
    if !valid {
        correspondence = None;
    }
    if !text.is_empty() {
        rows.wrap(text, width, preserve, hang, false);
        if MAPPED && !conversion::Conversion::validates(&rows.text, &rows.provenance, text, 0) {
            if let Some((_, _, _, Some(recipe))) = correspondence.as_mut() {
                recipe.joined.clear();
            }
            correspondence = None;
        }
    }
    match correspondence {
        Some((source, proof, output, Some(mut recipe))) => {
            let count = emit_formatted_rows::<MAPPED, TABS, KEEP_CLASSIFIED, CENTERED, _>(
                out,
                rows,
                text,
                color,
                style,
                frame_width,
                Some((source, proof, output)),
                &mut recipe,
            );
            recipe.joined.clear();
            count
        }
        other => emit_formatted_rows::<MAPPED, TABS, KEEP_CLASSIFIED, CENTERED, _>(
            out,
            rows,
            text,
            color,
            style,
            frame_width,
            other.map(|(source, proof, output, _)| (source, proof, output)),
            NoFormattedRecipe,
        ),
    }
}

/// Emit an explicitly source-free row through the same proof publisher as
/// source-bearing rows, without acquiring a canonical text lease.
fn push_source_free_row<const MAPPED: bool, const KEEP_CLASSIFIED: bool>(
    out: &mut String,
    runs: &mut Vec<provenance::Run>,
    layout: &mut conversion::Layout,
    source: &str,
) {
    let start = out.len();
    let first = runs.len();
    let checkpoint = layout.checkpoint();
    provenance::decoration_if::<MAPPED>(out, runs, "\n");
    if MAPPED {
        layout.publish_row::<KEEP_CLASSIFIED>(
            out,
            runs,
            start..out.len(),
            first,
            checkpoint,
            source,
        );
    }
}

struct FormattedCapture<'a> {
    wrapped: &'a [provenance::Run],
    expanded: &'a [provenance::Run],
    translated: &'a mut Vec<provenance::Run>,
    fragment: &'a mut Vec<provenance::Run>,
    text_len: usize,
    window: std::ops::Range<usize>,
    destination: usize,
}

/// Fragment-constant recipe policy selected before shared row emission.
trait FormattedRowRecipe {
    type Checkpoint;
    fn checkpoint(&self) -> Self::Checkpoint;
    fn capture_blank(&mut self, destination: usize);
    fn capture<const TABS: bool>(&mut self, input: FormattedCapture<'_>);
    fn publish<const KEEP_CLASSIFIED: bool>(
        &mut self,
        text: &str,
        runs: &mut Vec<provenance::Run>,
        window: std::ops::Range<usize>,
        first: usize,
        checkpoint: Self::Checkpoint,
        source: &str,
    );
}

struct NoFormattedRecipe;
impl FormattedRowRecipe for NoFormattedRecipe {
    type Checkpoint = ();
    fn checkpoint(&self) {}
    fn capture_blank(&mut self, _destination: usize) {}
    fn capture<const TABS: bool>(&mut self, _input: FormattedCapture<'_>) {}
    fn publish<const KEEP_CLASSIFIED: bool>(
        &mut self,
        text: &str,
        runs: &mut Vec<provenance::Run>,
        window: std::ops::Range<usize>,
        first: usize,
        _checkpoint: (),
        source: &str,
    ) {
        conversion::Conversion::publish_row::<KEEP_CLASSIFIED>(
            text, runs, window, first, source, 0,
        );
    }
}

impl FormattedRowRecipe for &mut FormattedRecipe<'_> {
    type Checkpoint = conversion::Checkpoint;
    fn checkpoint(&self) -> Self::Checkpoint {
        self.layout.checkpoint()
    }
    fn capture_blank(&mut self, destination: usize) {
        self.joined.capture(
            &[provenance::Run {
                kind: provenance::Kind::Copied,
                rendered: destination..destination,
                source: 0..0,
            }],
            self.layout,
        );
    }
    fn capture<const TABS: bool>(&mut self, input: FormattedCapture<'_>) {
        if TABS {
            // Tabs name row-local wrapped bytes. Compose to fragment bytes,
            // before the producer oracle rebases them to raw source.
            input.translated.clear();
            let identity = [provenance::Run {
                kind: provenance::Kind::Copied,
                rendered: 0..input.text_len,
                source: 0..input.text_len,
            }];
            provenance::compose_window_classified(
                input.translated,
                input.wrapped,
                &identity,
                input.window,
                0,
            );
            input.fragment.clear();
            provenance::compose_classified(input.fragment, input.expanded, input.translated);
            for run in input.fragment.iter_mut() {
                run.rendered.start += input.destination;
                run.rendered.end += input.destination;
            }
            self.joined.capture(input.fragment, self.layout);
        } else {
            self.joined
                .capture_window(input.wrapped, input.window, input.destination, self.layout);
        }
    }
    fn publish<const KEEP_CLASSIFIED: bool>(
        &mut self,
        text: &str,
        runs: &mut Vec<provenance::Run>,
        window: std::ops::Range<usize>,
        first: usize,
        checkpoint: Self::Checkpoint,
        source: &str,
    ) {
        self.layout
            .publish_row::<KEEP_CLASSIFIED>(text, runs, window, first, checkpoint, source);
    }
}

#[allow(clippy::too_many_arguments)] // One emitter with a statically selected recipe policy.
fn emit_formatted_rows<
    const MAPPED: bool,
    const TABS: bool,
    const KEEP_CLASSIFIED: bool,
    const CENTERED: bool,
    R: FormattedRowRecipe,
>(
    out: &mut String,
    rows: &mut WrapArena<MAPPED>,
    text: &str,
    color: bool,
    style: &str,
    frame_width: usize,
    mut correspondence: Option<(&str, &[provenance::Run], &mut Vec<provenance::Run>)>,
    mut recipe: R,
) -> usize {
    if text.is_empty() {
        let start = out.len();
        if let Some((source, proof, output)) = correspondence.as_mut() {
            let first = output.len();
            let checkpoint = recipe.checkpoint();
            recipe.capture_blank(start);
            for run in *proof {
                let mut run = run.clone();
                run.rendered.start += start;
                run.rendered.end += start;
                output.push(run);
            }
            provenance::decoration_if::<MAPPED>(out, output, "\n");
            recipe.publish::<KEEP_CLASSIFIED>(
                out,
                output,
                start..out.len(),
                first,
                checkpoint,
                source,
            );
        } else {
            out.push('\n');
        }
        return 1;
    }
    for row in 0..rows.ranges.len() {
        let start = out.len();
        let first_run = correspondence
            .as_ref()
            .map_or(0, |(_, _, output)| output.len());
        let checkpoint = recipe.checkpoint();
        let (from, to) = rows.ranges[row];
        let piece = if TABS {
            Cow::Borrowed(expand_tabs_in_arena::<MAPPED>(
                &rows.text[from..to],
                &mut rows.tab_provenance,
                &mut rows.tab_text,
            ))
        } else if CENTERED {
            std::borrow::Cow::Borrowed(&rows.text[from..to])
        } else {
            expand_tabs(&rows.text[from..to])
        };
        if CENTERED {
            let padding = frame_width.saturating_sub(visible_width(&piece)) / 2;
            if let Some((_, _, output)) = correspondence.as_mut() {
                provenance::decoration_spaces_if::<MAPPED>(out, output, padding);
            } else {
                push_spaces(out, padding);
            }
        }
        if color && !style.is_empty() {
            if let Some((_, _, output)) = correspondence.as_mut() {
                provenance::appearance_if::<MAPPED>(out, output, style);
            } else {
                out.push_str(style);
            }
        }
        recipe.capture::<TABS>(FormattedCapture {
            wrapped: &rows.provenance,
            expanded: &rows.tab_provenance,
            translated: &mut rows.translated,
            fragment: &mut rows.fragment_provenance,
            text_len: text.len(),
            window: from..to,
            destination: out.len(),
        });
        if MAPPED {
            if let Some((_, source, output)) = correspondence.as_mut() {
                if TABS {
                    rows.translated.clear();
                    provenance::compose_window_classified(
                        &mut rows.translated,
                        &rows.provenance,
                        source,
                        from..to,
                        0,
                    );
                    for run in &mut rows.tab_provenance {
                        run.rendered.start += out.len();
                        run.rendered.end += out.len();
                    }
                    provenance::compose_classified(output, &rows.tab_provenance, &rows.translated);
                } else {
                    provenance::compose_window_classified(
                        output,
                        &rows.provenance,
                        source,
                        from..to,
                        out.len(),
                    );
                }
            }
        }
        out.push_str(&piece);
        if color && !style.is_empty() {
            if let Some((_, _, output)) = correspondence.as_mut() {
                provenance::appearance_if::<MAPPED>(out, output, "\x1b[0m");
            } else {
                out.push_str("\x1b[0m");
            }
        }
        if let Some((_, _, output)) = correspondence.as_mut() {
            provenance::decoration_if::<MAPPED>(out, output, "\n");
        } else {
            out.push('\n');
        }
        if let Some((source, _, output)) = correspondence.as_mut() {
            recipe.publish::<KEEP_CLASSIFIED>(
                out,
                output,
                start..out.len(),
                first_run,
                checkpoint,
                source,
            );
        }
    }
    rows.ranges.len()
}

#[derive(Default)]
struct ParagraphArena<const MAPPED: bool> {
    layout: conversion::Layout,
    local_layout: conversion::Layout,
    conversion: conversion::Conversion,
    joined: conversion::Joined,
    text: String,
    /// Where each appended source line starts in `text`, with its number.
    line_starts: Vec<(usize, usize)>,
    /// The wrap arena, reused across flushes.
    rows: WrapArena<MAPPED>,
    list_continuation_indent: Option<usize>,
    /// Consumed source boundary of the last successfully admitted fragment.
    previous_source_end: Option<usize>,
    /// Plain rows: each appended source line stays its own row, unwrapped.
    per_line: bool,
}

impl<const MAPPED: bool> ParagraphArena<MAPPED> {
    /// Appends a source line: joined to the paragraph's text with a space,
    /// or in plain rows started on a row of its own after `indent` spaces.
    fn append_mapped(
        &mut self,
        text: &str,
        source: &str,
        source_line: usize,
        indent: usize,
        runs: &[provenance::Run],
    ) {
        let join = (!self.per_line && !self.text.is_empty()).then_some(conversion::ParagraphJoin {
            previous_source_end: self.previous_source_end,
        });
        if self.per_line {
            if !self.text.is_empty() {
                self.text.push('\n');
                if MAPPED {
                    self.conversion.decoration("\n");
                    self.joined.decoration(self.text.len() - 1..self.text.len());
                }
            }
            self.line_starts.push((self.text.len(), source_line));
            push_spaces(&mut self.text, indent);
            if MAPPED {
                let start = self.text.len() - indent;
                self.conversion.decoration(&self.text[start..]);
                self.joined.decoration(start..self.text.len());
            }
        } else {
            if self.text.is_empty() {
                push_spaces(&mut self.text, indent);
                if MAPPED {
                    let start = self.text.len() - indent;
                    self.conversion.decoration(&self.text[start..]);
                    self.joined.decoration(start..self.text.len());
                }
            } else {
                self.text.push(' ');
            }
            self.line_starts.push((self.text.len(), source_line));
        }
        let trimmed = text.trim();
        let from = text.len() - text.trim_start().len();
        let copy = provenance::Run {
            kind: crate::render::provenance::Kind::Copied,
            rendered: self.text.len()..self.text.len() + trimmed.len(),
            source: from..from + trimmed.len(),
        };
        if MAPPED {
            let admitted = if self.joined.enabled() {
                self.joined
                    .append(text, source, runs, copy.source, &mut self.text, join)
            } else if let Some(operations) =
                self.conversion
                    .append_paragraph(text, runs, copy.source, source, 0, join)
            {
                self.conversion.write(source, operations, &mut self.text);
                true
            } else {
                self.conversion.reject();
                self.text.push_str(trimmed);
                false
            };
            self.previous_source_end = admitted
                .then(|| {
                    runs.iter()
                        .filter(|run| run.kind.has_source())
                        .map(|run| run.source.end)
                        .max()
                })
                .flatten();
        } else {
            self.text.push_str(trimmed);
        }
    }

    fn flush(
        &mut self,
        out: &mut String,
        source_first_lines: &mut Vec<Option<usize>>,
        source_lines: &mut Vec<Option<usize>>,
        output_runs: &mut Vec<provenance::Run>,
        width: usize,
    ) -> usize {
        // A list item kept open across a hard line break ends here too, even
        // when the break left no text behind.
        self.list_continuation_indent.take();
        if self.text.is_empty() {
            return 0;
        }
        if self.per_line {
            if MAPPED {
                let copy = provenance::Run {
                    kind: crate::render::provenance::Kind::Copied,
                    rendered: out.len()..out.len() + self.text.len(),
                    source: 0..self.text.len(),
                };
                if self.joined.enabled() {
                    let mut rendered = copy.rendered.start;
                    let mut converted = 0;
                    for row in self.text.split('\n') {
                        let end = rendered + row.len();
                        let row_copy = provenance::Run {
                            kind: provenance::Kind::Copied,
                            rendered: rendered..end,
                            source: converted..converted + row.len(),
                        };
                        let first = self
                            .joined
                            .capture(std::slice::from_ref(&row_copy), &mut self.layout);
                        let window = rendered..end + 1;
                        if self.joined.covers_window(
                            std::slice::from_ref(&row_copy),
                            row_copy.rendered.clone(),
                        ) {
                            self.layout.register_row(window.clone(), first);
                        }
                        self.layout.positions_since(first, window, output_runs);
                        rendered = end + 1;
                        converted += row.len() + 1;
                    }
                } else {
                    self.conversion.compose(&[copy], output_runs);
                }
            }
            let rows = self.line_starts.len();
            for (row, (_, line)) in self.text.split('\n').zip(&self.line_starts) {
                out.push_str(row);
                out.push('\n');
                source_first_lines.push(Some(*line));
                source_lines.push(Some(*line));
            }
            self.text.clear();
            self.previous_source_end = None;
            self.line_starts.clear();
            self.conversion.clear();
            self.joined.clear();
            return rows;
        }
        self.rows
            .wrap_into::<true>(out, &self.text, width, false, Hang::Marker, true);
        if MAPPED {
            if self.joined.enabled() {
                let admitted = self
                    .rows
                    .ranges
                    .first()
                    .zip(self.rows.ranges.last())
                    .is_some_and(|(&(start, _), &(_, end))| {
                        conversion::Conversion::validates_window(
                            out,
                            &self.rows.provenance,
                            start..end + 1,
                            &self.text,
                            0,
                        )
                    });
                for &(start, end) in &self.rows.ranges {
                    let window = start..end + 1;
                    let first = self.joined.capture_window(
                        &self.rows.provenance,
                        start..end,
                        start,
                        &mut self.layout,
                    );
                    if admitted && self.joined.covers_window(&self.rows.provenance, start..end) {
                        self.layout.register_row(window.clone(), first);
                    }
                    // The new directory is a comparison seam. Preserve the
                    // existing partial source maps when a recipe is unproved.
                    self.layout.positions_since(first, window, output_runs);
                }
            } else {
                self.conversion.compose(&self.rows.provenance, output_runs);
            }
        }
        // Word offsets only grow from row to row, so one cursor over the
        // line starts maps them all to source lines.
        let starts = &self.line_starts;
        let mut cursor = 0;
        let mut line_at = |offset: usize| {
            while starts
                .get(cursor + 1)
                .is_some_and(|(start, _)| *start <= offset)
            {
                cursor += 1;
            }
            starts.get(cursor).map(|(_, line)| *line)
        };
        for words in &self.rows.words {
            let (first, last) = words.map_or((None, None), |(first, last)| {
                (line_at(first), line_at(last))
            });
            source_first_lines.push(first);
            source_lines.push(last);
        }
        self.text.clear();
        self.previous_source_end = None;
        self.line_starts.clear();
        self.conversion.clear();
        self.joined.clear();
        self.rows.ranges.len()
    }
}

const FRAME_COLOR: FaceId = faces::ORG_BLOCK_BORDER;
const FRAME_BG: FaceId = faces::ORG_BLOCK;

/// Everything one render reads.
#[derive(Clone, Copy)]
pub(crate) struct RenderInput<'a> {
    pub(crate) source: &'a str,
    pub(crate) width: usize,
    pub(crate) color: bool,
    pub(crate) folded: &'a Folds,
    pub(crate) show_drawers: bool,
    /// Whether source blocks are highlighted as they render; otherwise
    /// they are framed and their colour is left to the viewer's
    /// background highlighter.
    pub(crate) highlight_source_blocks: bool,
    pub(crate) layout: ParagraphLayout,
    /// The spans of `source` its projection marked literal.
    pub(crate) literals: LiteralView<'a>,
    /// The TODO keywords of the document `source` belongs to, which may
    /// declare them outside it; `None` reads the declarations of `source`
    /// itself.
    pub(crate) todo: Option<&'a TodoKeywords>,
}

/// The renderer: the fused single pass ([`fused`]) with its arenas, kept
/// between renders so a warm render allocates nothing, and the reference
/// renderer for text the pass refuses. Every render goes through here; a
/// window keeps one, other callers use a fresh one through
/// [`render_view_with_source_highlighting`].
pub(crate) type Renderer = RendererImpl<false>;
pub(crate) type PositionRenderer = RendererImpl<true>;

#[derive(Default)]
pub(crate) struct RendererImpl<const MAPPED: bool, const KEEP_CLASSIFIED: bool = false> {
    fused: fused::FusedImpl<MAPPED, KEEP_CLASSIFIED>,
    conversions: Option<(Arc<conversion::Facts>, usize)>,
}

impl<const MAPPED: bool, const KEEP_CLASSIFIED: bool> RendererImpl<MAPPED, KEEP_CLASSIFIED> {
    pub(crate) fn set_conversion_facts(&mut self, facts: Arc<conversion::Facts>, base: usize) {
        self.conversions = Some((facts, base));
    }
    /// Renders `input` into `out`, reusing its buffers. When the fused pass
    /// refuses the text, the reference renderer draws it, the refusal is
    /// kept in `out.fallback`.
    pub(crate) fn render(&mut self, input: &RenderInput<'_>, out: &mut RenderOutput) {
        out.map_revision = None;
        out.owned_targets.clear();
        #[cfg(test)]
        {
            out.recipe_index_layout = None;
            out.recipe_source_complete = false;
        }
        self.fused.conversions = self.conversions.clone();
        match self.fused.render(input) {
            Ok(()) => self.fused.move_into(input.source, out),
            Err(refused) => {
                *out = render_reference_with_policy::<MAPPED, KEEP_CLASSIFIED>(
                    input,
                    self.conversions.clone(),
                );
                out.fallback = Some(refused);
            }
        }
    }
}

pub(crate) fn render_view(
    source: &str,
    width: usize,
    color: bool,
    folded: &Folds,
    show_drawers: bool,
) -> RenderOutput {
    render_view_with_literals(
        source,
        width,
        color,
        folded,
        show_drawers,
        LiteralView::NONE,
    )
}

/// [`render_view`] of text with literal spans.
pub(crate) fn render_view_with_literals(
    source: &str,
    width: usize,
    color: bool,
    folded: &Folds,
    show_drawers: bool,
    literals: LiteralView<'_>,
) -> RenderOutput {
    render_view_with_layout(
        source,
        width,
        color,
        folded,
        show_drawers,
        ParagraphLayout::for_tree(Decorations::Terminal),
        literals,
    )
}

/// Render `source` at `width`. `literals` are the spans of `source` its
/// projection marked literal.
pub(crate) fn render_view_with_layout(
    source: &str,
    width: usize,
    color: bool,
    folded: &Folds,
    show_drawers: bool,
    layout: ParagraphLayout,
    literals: LiteralView<'_>,
) -> RenderOutput {
    render_view_with_source_highlighting(
        source,
        width,
        color,
        folded,
        show_drawers,
        true,
        layout,
        literals,
        None,
    )
}

/// Renders once, through a fresh [`Renderer`]. `todo` is the keyword table
/// of the document `source` belongs to ([`RenderInput::todo`]).
#[allow(clippy::too_many_arguments)] // Each is one input of the rendered rows.
pub(crate) fn render_view_with_source_highlighting(
    source: &str,
    width: usize,
    color: bool,
    folded: &Folds,
    show_drawers: bool,
    highlight_source_blocks: bool,
    layout: ParagraphLayout,
    literals: LiteralView<'_>,
    todo: Option<&TodoKeywords>,
) -> RenderOutput {
    let mut out = RenderOutput::default();
    Renderer::default().render(
        &RenderInput {
            source,
            width,
            color,
            folded,
            show_drawers,
            highlight_source_blocks,
            layout,
            literals,
            todo,
        },
        &mut out,
    );
    out
}

/// The reference renderer: orgize's parse, then the rows. It draws
/// everything the fused pass refuses, and is what the pass is compared
/// with.
#[cfg(test)]
fn render_reference(input: &RenderInput<'_>) -> RenderOutput {
    render_reference_impl::<false>(input)
}

#[cfg(test)]
fn render_reference_impl<const MAPPED: bool>(input: &RenderInput<'_>) -> RenderOutput {
    render_reference_with_conversions::<MAPPED>(input, None)
}
#[cfg(test)]
fn render_reference_with_conversions<const MAPPED: bool>(
    input: &RenderInput<'_>,
    conversions: Option<(Arc<conversion::Facts>, usize)>,
) -> RenderOutput {
    render_reference_with_policy::<MAPPED, false>(input, conversions)
}

fn render_reference_with_policy<const MAPPED: bool, const KEEP_CLASSIFIED: bool>(
    input: &RenderInput<'_>,
    conversions: Option<(Arc<conversion::Facts>, usize)>,
) -> RenderOutput {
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
    let rules = layout.markup_rules();
    let structure = visible_source_with_rules(source, folded, show_drawers, rules, literals, todo);
    let labels = custom_id_labels(source, &structure);
    let fill_width = layout.width(width);
    let clip_width = width;
    let width = layout.columns(width);
    let table_widths = table_layouts(
        source,
        &structure,
        &labels,
        width,
        clip_width,
        width.saturating_mul(8) / 10,
        layout.decorations.is_plain(),
    );
    let OrgStructure {
        excluded,
        headings,
        inline,
        drawers,
        folded_lines,
        latex_environments,
        blocks,
        centers,
        display_math,
        multiline_links,
        entities,
        code_fences,
        #[cfg(test)]
            hidden_headings: _,
        hidden_metadata: _,
    } = structure;
    let inline = Markup::new(&inline, &entities, &code_fences).plain(layout.decorations.is_plain());
    let mut block_cursor = 0;
    let mut center_cursor = 0;
    let mut code_end_line = 0;
    // Reserve the whole output once: growing a document-sized string by
    // doubling copies it again at every step. Rows run close to one per
    // source line; styling adds about half the source's bytes.
    let source_rows = source.bytes().filter(|byte| *byte == b'\n').count() + 1;
    let mut out = String::with_capacity(source.len() + source.len() / 2);
    let mut rendered_headings = Vec::new();
    let mut source_first_lines = Vec::with_capacity(source_rows);
    let mut source_lines = Vec::with_capacity(source_rows);
    let mut provenance = Vec::new();
    let mut line_provenance = Vec::new();
    let mut code_blocks: Vec<CodeBlockSpan> = Vec::new();
    let mut drawn = Vec::new();
    let mut active_code_span: Option<usize> = None;
    let mut row = 0;
    let mut offset = 0;
    let mut excluded_cursor = 0;
    let mut drawer_cursor = 0;
    let mut latex_cursor = 0;
    let mut blank_count = 0;
    let mut preformatted = literals
        .within(0..source.len())
        .filter(|span| span.kind == LiteralKind::Line)
        .peekable();
    let mut in_table = false;
    let mut last_visible_was_table = false;
    let mut table_row_cursor = 0;
    let mut table_group_cursor = 0;
    let mut heading_cursor = 0;
    let mut code: Option<CodeBlock> = None;
    // A plain block has no `CodeBlock`: its rows are its own lines.
    let mut plain_block = false;
    let mut paragraph = ParagraphArena::<MAPPED> {
        per_line: layout.decorations.is_plain(),
        ..ParagraphArena::<MAPPED>::default()
    };
    let (facts, base) = conversions.map_or((None, 0), |(facts, base)| (Some(facts), base));
    paragraph.joined.configure(
        facts,
        base,
        conversion::Policy {
            theme: faces::generation(),
            plain: layout.decorations.is_plain(),
            color,
            markers: faces::settings().hides_emphasis_markers(),
        },
    );
    let mut heading_rows = WrapArena::<MAPPED>::default();
    let mut current_level = 0;
    let mut math = DisplayMath {
        source,
        ranges: &display_math,
        cursor: 0,
        resume: 0,
    };
    let mut display_pending = false;
    let mut links = MultilineLinks {
        source,
        ranges: &multiline_links,
        cursor: 0,
    };
    let mut in_center = false;
    for (source_index, raw) in source.split_inclusive('\n').enumerate() {
        let source_line = source_index + 1;
        let line = raw.trim_end_matches(['\r', '\n']);
        let line_end = offset + raw.len();
        let link_range = if multiline_links.is_empty() {
            None
        } else {
            links.at(offset).filter(|range| range.0 < line_end)
        };
        let hidden = excluded_overlaps(&excluded, &mut excluded_cursor, offset, line_end);
        if hidden {
            in_table = false;
            let count = paragraph.flush(
                &mut out,
                &mut source_first_lines,
                &mut source_lines,
                &mut provenance,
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
                    &mut provenance,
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
                let (text, display) = org_text_with_display_math_mapped::<MAPPED>(
                    &line[..line.len() - break_marker],
                    line_offset,
                    false,
                    inline,
                    color,
                    &labels,
                    &mut math,
                    &mut links,
                    &mut drawn,
                    &mut line_provenance,
                );
                if display {
                    row += paragraph.flush(
                        &mut out,
                        &mut source_first_lines,
                        &mut source_lines,
                        &mut provenance,
                        fill_width,
                    );
                    display_pending = true;
                }
                paragraph.append_mapped(
                    &text,
                    source,
                    source_line,
                    layout.body_indent(current_level),
                    &line_provenance,
                );
                if break_marker > 0 || layout.markdown && line.ends_with("  ") {
                    row += paragraph.flush(
                        &mut out,
                        &mut source_first_lines,
                        &mut source_lines,
                        &mut provenance,
                        fill_width,
                    );
                }
                blank_count = 0;
                last_visible_was_table = false;
                offset = line_end;
                continue;
            }
        }
        if !in_center && link_range.is_some_and(|range| range.0 < offset) {
            // A parsed description continuation is paragraph text, even if
            // it starts like a list, keyword or other structural element.
            line_provenance.clear();
            let (text, _) = org_text_with_display_math_mapped::<MAPPED>(
                line,
                offset,
                false,
                inline,
                color,
                &labels,
                &mut math,
                &mut links,
                &mut drawn,
                &mut line_provenance,
            );
            if !text.trim().is_empty() {
                let indent = if layout.decorations.is_plain() {
                    line.len() - line.trim_start().len()
                } else {
                    layout.body_indent(current_level)
                        + paragraph.list_continuation_indent.unwrap_or(0)
                };
                paragraph.append_mapped(&text, source, source_line, indent, &line_provenance);
            }
            offset = line_end;
            continue;
        }
        let center = block_at(&centers, &mut center_cursor, offset)
            .filter(|center| offset == center.begin || offset == center.end_line);
        if let Some(center) = center {
            row += paragraph.flush(
                &mut out,
                &mut source_first_lines,
                &mut source_lines,
                &mut provenance,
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
                &mut provenance,
                fill_width,
            );
            row += count;
            if !in_table && last_visible_was_table && !out.ends_with("\n\n") {
                push_source_free_row::<MAPPED, KEEP_CLASSIFIED>(
                    &mut out,
                    &mut provenance,
                    &mut paragraph.layout,
                    source,
                );
                source_first_lines.push(None);
                source_lines.push(None);
                row += 1;
            }
            in_table = true;
            last_visible_was_table = true;
            blank_count = 0;
            let plain = layout.decorations.is_plain();
            let indent = " ".repeat(if plain { 0 } else { current_level });
            let mut table_written = 0;
            let first_table_drawn = drawn.len();
            paragraph.local_layout.clear();
            for (index, visual) in table::render_table_row::<MAPPED>(
                line,
                offset,
                widths,
                inline,
                color,
                layout.decorations,
                &labels,
                (&mut drawn, &mut line_provenance),
                MAPPED.then_some((
                    &mut paragraph.joined,
                    &mut paragraph.local_layout,
                    &mut paragraph.rows.fragment_provenance,
                )),
            )
            .into_iter()
            .enumerate()
            {
                let row_start = out.len();
                let first_run = provenance.len();
                let checkpoint = paragraph.layout.checkpoint();
                let prefix_width = if plain { 0 } else { 2 };
                if in_center && !plain {
                    provenance::decoration_spaces_if::<MAPPED>(
                        &mut out,
                        &mut provenance,
                        width.saturating_sub(prefix_width + visible_width(&visual)) / 2,
                    );
                } else {
                    provenance::decoration_if::<MAPPED>(&mut out, &mut provenance, &indent);
                }
                if !plain {
                    if index == 0 {
                        provenance::decoration_if::<MAPPED>(&mut out, &mut provenance, "  ");
                    } else {
                        if color {
                            provenance::appearance_if::<MAPPED>(
                                &mut out,
                                &mut provenance,
                                faces::LINE_WRAP_CONTINUATION.ansi,
                            );
                        }
                        provenance::decoration_if::<MAPPED>(&mut out, &mut provenance, "↪");
                        if color {
                            provenance::appearance_if::<MAPPED>(
                                &mut out,
                                &mut provenance,
                                "\x1b[0m",
                            );
                        }
                        provenance::decoration_if::<MAPPED>(&mut out, &mut provenance, " ");
                    }
                }
                if MAPPED {
                    provenance::translate_window_classified(
                        &mut provenance,
                        &line_provenance,
                        table_written..table_written + visual.len(),
                        out.len(),
                    );
                }
                let admitted = MAPPED
                    && paragraph.layout.transfer_window(
                        &paragraph.local_layout,
                        table_written..table_written + visual.len(),
                        out.len(),
                    );
                table_written += visual.len();
                out.push_str(&visual);
                let clipped = group.clipped
                    && table::clip_table_row::<MAPPED>(
                        &mut out,
                        &mut provenance,
                        (first_run, row_start),
                        clip_width,
                        &mut drawn,
                        first_table_drawn,
                        color,
                    );
                if clipped {
                    paragraph.layout.rollback(checkpoint);
                }
                provenance::decoration_if::<MAPPED>(&mut out, &mut provenance, "\n");
                if MAPPED {
                    if admitted && !clipped {
                        paragraph.layout.publish_row::<KEEP_CLASSIFIED>(
                            &out,
                            &mut provenance,
                            row_start..out.len(),
                            first_run,
                            checkpoint,
                            source,
                        );
                    } else {
                        conversion::Conversion::publish_row::<KEEP_CLASSIFIED>(
                            &out,
                            &mut provenance,
                            row_start..out.len(),
                            first_run,
                            source,
                            0,
                        );
                    }
                }
                source_first_lines.push(Some(source_line));
                source_lines.push(Some(source_line));
                row += 1;
            }
            offset = line_end;
            continue;
        }
        in_table = false;
        let trimmed = line.trim_start();
        let block_start = if code.is_none() && !plain_block {
            block_at(&blocks, &mut block_cursor, offset).filter(|block| block.begin == offset)
        } else {
            None
        };
        if block_start.is_some() || code.is_some() || plain_block {
            last_visible_was_table = false;
            let count = paragraph.flush(
                &mut out,
                &mut source_first_lines,
                &mut source_lines,
                &mut provenance,
                fill_width,
            );
            row += count;
            blank_count = 0;
            let indent = " ".repeat(layout.body_indent(current_level));
            let is_end = (code.is_some() || plain_block) && offset == code_end_line;
            if let Some(block) = block_start {
                code_end_line = block.end_line;
            }
            line_provenance.clear();
            paragraph.local_layout.clear();
            let mut recipe_suffix = 0;
            let mut plain_content = None;
            let lines = if layout.decorations.is_plain() {
                // Plain rows keep the block's own lines: the `#+begin_` and
                // `#+end_` lines trimmed, the content as typed.
                let shown = if block_start.is_some() || is_end {
                    trimmed.trim_end()
                } else {
                    line.trim_end()
                };
                let shown_start = offset + shown.as_ptr() as usize - line.as_ptr() as usize;
                plain_content = MAPPED.then_some((shown.len(), shown_start));
                if MAPPED && shown.is_empty() {
                    provenance::blank_if::<MAPPED>(
                        &mut line_provenance,
                        0,
                        shown_start..shown_start,
                    );
                }
                if MAPPED && !shown.is_empty() {
                    let start = offset
                        + if block_start.is_some() || is_end {
                            line.len() - line.trim_start().len()
                        } else {
                            0
                        };
                    provenance::push(
                        &mut line_provenance,
                        provenance::Run {
                            kind: provenance::Kind::Copied,
                            rendered: 0..shown.len(),
                            source: start..start + shown.len(),
                        },
                    );
                }
                if block_start.is_some() {
                    let folded = folded_lines.binary_search(&offset).is_ok();
                    plain_block = !folded;
                    let mark = if folded { Fold::Block.mark() } else { "" };
                    if MAPPED && !mark.is_empty() {
                        provenance::push(
                            &mut line_provenance,
                            provenance::Run {
                                kind: provenance::Kind::Decoration,
                                rendered: shown.len()..shown.len() + mark.len(),
                                source: 0..0,
                            },
                        );
                    }
                    vec![format!("{}{mark}", trimmed.trim_end())]
                } else if is_end {
                    vec![trimmed.trim_end().to_owned()]
                } else {
                    vec![line.trim_end().to_owned()]
                }
            } else if let Some(block) = code.as_mut() {
                if is_end {
                    vec![block.border_mapped::<MAPPED>(
                        false,
                        color,
                        None,
                        &mut line_provenance,
                        MAPPED.then_some((
                            &mut paragraph.joined,
                            &mut paragraph.local_layout,
                            &mut paragraph.rows.fragment_provenance,
                        )),
                    )]
                } else {
                    block.content_mapped::<MAPPED>(
                        line,
                        color,
                        Some((offset, &mut drawn)),
                        (offset, &mut line_provenance),
                        MAPPED.then_some((
                            &mut paragraph.joined,
                            &mut paragraph.local_layout,
                            &mut paragraph.rows.fragment_provenance,
                        )),
                    )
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
                // A folded block shows its top border only, narrower by
                // the fold's mark drawn after it; its other lines are hidden.
                let folded = folded_lines.binary_search(&offset).is_ok();
                let mark = if folded { Fold::Block.mark() } else { "" };
                let block = CodeBlock::new(
                    &kind,
                    &label,
                    qualifier.or((kind == "src").then_some("text")),
                    width.saturating_sub(indent.len() + visible_width(mark)),
                    color && highlight_source_blocks && !folded,
                );
                let mut header = block.border_mapped::<MAPPED>(
                    true,
                    color,
                    Some((line, offset)),
                    &mut line_provenance,
                    MAPPED.then_some((
                        &mut paragraph.joined,
                        &mut paragraph.local_layout,
                        &mut paragraph.rows.fragment_provenance,
                    )),
                );
                recipe_suffix = mark.len();
                provenance::decoration_if::<MAPPED>(&mut header, &mut line_provenance, mark);
                if !folded {
                    code = Some(block);
                }
                if qualifier.is_some() && color && !highlight_source_blocks && !folded {
                    active_code_span = Some(code_blocks.len());
                    code_blocks.push(CodeBlockSpan {
                        start_row: row,
                        end_row: 0,
                        start_byte: offset,
                        end_byte: 0,
                        indent: indent.len(),
                    });
                }
                vec![header]
            };
            if let Some((len, start)) = plain_content {
                let proof = [provenance::Run {
                    kind: provenance::Kind::Copied,
                    rendered: 0..len,
                    source: start..start + len,
                }];
                let checkpoint = paragraph.local_layout.checkpoint();
                if paragraph
                    .joined
                    .admit_fragment(&lines[0][..len], &proof, source, 0)
                {
                    paragraph.joined.capture(
                        &[provenance::Run {
                            kind: provenance::Kind::Copied,
                            rendered: 0..len,
                            source: 0..len,
                        }],
                        &mut paragraph.local_layout,
                    );
                    paragraph
                        .local_layout
                        .register_since(0..lines[0].len(), checkpoint, true);
                }
                paragraph.joined.clear();
            }
            let mut block_written = 0;
            for visual in lines {
                let row_start = out.len();
                let first_run = provenance.len();
                let checkpoint = paragraph.layout.checkpoint();
                provenance::decoration_if::<MAPPED>(&mut out, &mut provenance, &indent);
                if MAPPED {
                    provenance::translate_window_classified(
                        &mut provenance,
                        &line_provenance,
                        block_written..block_written + visual.len(),
                        out.len(),
                    );
                }
                let admitted = MAPPED
                    && paragraph.layout.transfer_window(
                        &paragraph.local_layout,
                        block_written..block_written + visual.len() - recipe_suffix,
                        out.len(),
                    );
                block_written += visual.len();
                out.push_str(&visual);
                provenance::decoration_if::<MAPPED>(&mut out, &mut provenance, "\n");
                if MAPPED {
                    if admitted {
                        paragraph.layout.publish_row::<KEEP_CLASSIFIED>(
                            &out,
                            &mut provenance,
                            row_start..out.len(),
                            first_run,
                            checkpoint,
                            source,
                        );
                    } else {
                        conversion::Conversion::publish_row::<KEEP_CLASSIFIED>(
                            &out,
                            &mut provenance,
                            row_start..out.len(),
                            first_run,
                            source,
                            0,
                        );
                    }
                }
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
                plain_block = false;
            }
            offset = line_end;
            continue;
        }
        if in_center {
            row += paragraph.flush(
                &mut out,
                &mut source_first_lines,
                &mut source_lines,
                &mut provenance,
                fill_width,
            );
            let leading = line.len() - trimmed.len();
            let (text, _) = org_text_with_display_math_mapped::<MAPPED>(
                trimmed,
                line_offset + leading,
                layout.markdown,
                inline,
                color,
                &labels,
                &mut math,
                &mut links,
                &mut drawn,
                &mut line_provenance,
            );
            if text.trim().is_empty() && link_range.is_some() && !layout.decorations.is_plain() {
                offset = line_end;
                continue;
            }
            if text.is_empty() {
                provenance::blank_if::<MAPPED>(
                    &mut line_provenance,
                    0,
                    line_offset..line_offset + line.len(),
                );
            }
            let count = push_formatted::<MAPPED, KEEP_CLASSIFIED>(
                &mut out,
                &mut heading_rows,
                &text,
                fill_width,
                false,
                false,
                "",
                None,
                FormattedPlacement::Centered {
                    frame_width: if layout.decorations.is_plain() {
                        0
                    } else {
                        width
                    },
                },
                Some((
                    source,
                    &line_provenance,
                    &mut provenance,
                    Some(FormattedRecipe {
                        joined: &mut paragraph.joined,
                        layout: &mut paragraph.layout,
                        prefix: 0,
                    }),
                )),
            );
            source_first_lines.extend(std::iter::repeat_n(Some(source_line), count));
            source_lines.extend(std::iter::repeat_n(Some(source_line), count));
            row += count;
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
        // Where a heading's title text starts: its rows wrap under it.
        let mut title_offset = None;
        line_provenance.clear();
        while preformatted.peek().is_some_and(|span| span.end <= offset) {
            preformatted.next();
        }
        let literal_row = preformatted
            .peek()
            .is_some_and(|span| span.start < offset + line.len());
        let (mut text, preserve) = if literal_row {
            let mut text = String::with_capacity(line.len());
            // Generated literal rows have a prose escape before their literal
            // range. It protects parsing, but is not displayed content. A
            // zero-width character inside the actual literal stays untouched.
            let start = preformatted
                .peek()
                .map_or(0, |span| span.start.saturating_sub(offset));
            let marker = crate::document::MARKDOWN_PROSE_ESCAPE;
            let hidden = line
                .get(..start)
                .filter(|prefix| {
                    prefix.ends_with(marker)
                        && prefix[..prefix.len() - marker.len_utf8()]
                            .bytes()
                            .all(|byte| matches!(byte, b' ' | b'\t'))
                })
                .map(|_| start - marker.len_utf8());
            if let Some(hidden) = hidden {
                provenance::copy_if::<MAPPED>(
                    &mut text,
                    &mut line_provenance,
                    &line[..hidden],
                    offset,
                );
                provenance::hidden_if::<MAPPED>(
                    &mut line_provenance,
                    text.len(),
                    offset + hidden..offset + start,
                );
                provenance::copy_if::<MAPPED>(
                    &mut text,
                    &mut line_provenance,
                    &line[start..],
                    offset + start,
                );
            } else {
                provenance::copy_if::<MAPPED>(&mut text, &mut line_provenance, line, offset);
            }
            (text, true)
        } else if let Some(heading) = heading {
            let level = heading.level;
            let title = headings.title(heading);
            let keyword = headings.keyword(heading, source);
            let face = heading.keyword.face();
            let title_start = heading.title_start;
            // Deeper nesting keeps its bullet and face but no more indent,
            // so a title and its body always have room at this width.
            current_level = level.min((width / 3).max(1));
            style = heading_style(level, face == Some("DONE"));
            // A title keeps the heading face after an emphasis or link.
            let title_style = style;
            let mut headline = String::new();
            for star in 1..current_level {
                if color {
                    provenance::appearance_if::<MAPPED>(
                        &mut headline,
                        &mut line_provenance,
                        faces::ORG_HIDE.ansi,
                    );
                }
                provenance::copy_if::<MAPPED>(
                    &mut headline,
                    &mut line_provenance,
                    "*",
                    offset + star - 1,
                );
                if color {
                    provenance::appearance_if::<MAPPED>(
                        &mut headline,
                        &mut line_provenance,
                        "\x1b[0m",
                    );
                }
            }
            if color {
                provenance::appearance_if::<MAPPED>(
                    &mut headline,
                    &mut line_provenance,
                    heading_style(level, false),
                );
            }
            provenance::heading_star_if::<MAPPED>(
                &mut headline,
                &mut line_provenance,
                heading_bullet(level, layout.decorations),
                offset + level - 1,
            );
            if color {
                provenance::appearance_if::<MAPPED>(&mut headline, &mut line_provenance, "\x1b[0m");
            }
            if layout.headings.level_numbers {
                if color {
                    provenance::appearance_if::<MAPPED>(
                        &mut headline,
                        &mut line_provenance,
                        faces::ORG_LEVEL_NUMBER.ansi,
                    );
                }
                let number_start = headline.len();
                push_subscript_number(&mut headline, level);
                if MAPPED {
                    provenance::push(
                        &mut line_provenance,
                        provenance::Run {
                            kind: provenance::Kind::Decoration,
                            rendered: number_start..headline.len(),
                            source: 0..0,
                        },
                    );
                }
                if color {
                    provenance::appearance_if::<MAPPED>(
                        &mut headline,
                        &mut line_provenance,
                        "\x1b[0m",
                    );
                }
            }
            if color {
                provenance::appearance_if::<MAPPED>(&mut headline, &mut line_provenance, style);
            }
            provenance::decoration_if::<MAPPED>(&mut headline, &mut line_provenance, " ");
            if let Some(word) = keyword {
                // A keyword with a face of its own keeps it; any other
                // borrows the TODO or DONE face. The mode's own keywords
                // (such as `*log*`'s levels) are not task states and have
                // no marker.
                let marker = if layout.mode_keyword_face(word).is_some() {
                    None
                } else {
                    heading.keyword.marker()
                };
                let keyword_face = if color {
                    let own = layout.keyword_face(word);
                    if own.is_empty() {
                        todo_style(face.unwrap_or(""))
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
                    provenance::appearance_if::<MAPPED>(
                        &mut headline,
                        &mut line_provenance,
                        keyword_face,
                    );
                    if part == word {
                        provenance::copy_if::<MAPPED>(
                            &mut headline,
                            &mut line_provenance,
                            part,
                            word.as_ptr() as usize - source.as_ptr() as usize,
                        );
                    } else if layout.headings.keyword_markers == KeywordMarkers::Replace {
                        provenance::replacement_if::<MAPPED>(
                            &mut headline,
                            &mut line_provenance,
                            part,
                            (word.as_ptr() as usize - source.as_ptr() as usize)
                                ..(word.as_ptr() as usize - source.as_ptr() as usize) + word.len(),
                        );
                    } else {
                        provenance::decoration_if::<MAPPED>(
                            &mut headline,
                            &mut line_provenance,
                            part,
                        );
                    }
                    if color {
                        provenance::appearance_if::<MAPPED>(
                            &mut headline,
                            &mut line_provenance,
                            "\x1b[0m",
                        );
                        provenance::appearance_if::<MAPPED>(
                            &mut headline,
                            &mut line_provenance,
                            style,
                        );
                    }
                    provenance::decoration_if::<MAPPED>(&mut headline, &mut line_provenance, " ");
                }
            }
            if heading.priority_len != 0 {
                if color {
                    provenance::appearance_if::<MAPPED>(
                        &mut headline,
                        &mut line_provenance,
                        ORG_PRIORITY_COLOR.ansi,
                    );
                }
                provenance::copy_if::<MAPPED>(
                    &mut headline,
                    &mut line_provenance,
                    &source[heading.priority_start
                        ..heading.priority_start + usize::from(heading.priority_len)],
                    heading.priority_start,
                );
                if color {
                    provenance::appearance_if::<MAPPED>(
                        &mut headline,
                        &mut line_provenance,
                        "\x1b[0m",
                    );
                    provenance::appearance_if::<MAPPED>(&mut headline, &mut line_provenance, style);
                }
                provenance::decoration_if::<MAPPED>(&mut headline, &mut line_provenance, " ");
            }
            title_offset = Some(headline.len());
            if keyword.is_none() {
                if let Some(rest) = title.strip_prefix("COMMENT ") {
                    if color {
                        provenance::appearance_if::<MAPPED>(
                            &mut headline,
                            &mut line_provenance,
                            ORG_COMMENT_COLOR.ansi,
                        );
                    }
                    provenance::copy_if::<MAPPED>(
                        &mut headline,
                        &mut line_provenance,
                        "COMMENT",
                        title_start,
                    );
                    if color {
                        provenance::appearance_if::<MAPPED>(
                            &mut headline,
                            &mut line_provenance,
                            "\x1b[0m",
                        );
                        provenance::appearance_if::<MAPPED>(
                            &mut headline,
                            &mut line_provenance,
                            style,
                        );
                    }
                    provenance::decoration_if::<MAPPED>(&mut headline, &mut line_provenance, " ");
                    append_inline_mapped::<MAPPED>(
                        &mut headline,
                        &mut line_provenance,
                        rest,
                        title_start + 8,
                        inline,
                        color,
                        &labels,
                        title_style,
                        &mut drawn,
                    );
                } else {
                    append_inline_mapped::<MAPPED>(
                        &mut headline,
                        &mut line_provenance,
                        title,
                        title_start,
                        inline,
                        color,
                        &labels,
                        title_style,
                        &mut drawn,
                    );
                }
            } else {
                append_inline_mapped::<MAPPED>(
                    &mut headline,
                    &mut line_provenance,
                    title,
                    title_start,
                    inline,
                    color,
                    &labels,
                    title_style,
                    &mut drawn,
                );
            }
            let mapped_title_start = title_start
                + if keyword.is_none() && title.starts_with("COMMENT ") {
                    8
                } else {
                    0
                };
            provenance::prefix_if::<MAPPED>(
                &mut line_provenance,
                title_offset.unwrap(),
                offset..mapped_title_start,
            );
            let tags = headings.tags(heading);
            let title_end = title_start + title.len();
            let tag_start = offset + line.trim_end().len() - tags.len();
            provenance::hidden_if::<MAPPED>(
                &mut line_provenance,
                headline.len(),
                title_end..tag_start,
            );
            if !tags.is_empty() {
                provenance::decoration_if::<MAPPED>(&mut headline, &mut line_provenance, "  ");
                if color {
                    // The title's weight ends before the tags.
                    provenance::appearance_if::<MAPPED>(
                        &mut headline,
                        &mut line_provenance,
                        "\x1b[0m",
                    );
                    provenance::appearance_if::<MAPPED>(
                        &mut headline,
                        &mut line_provenance,
                        ORG_TAG_COLOR.ansi,
                    );
                }
                provenance::copy_if::<MAPPED>(&mut headline, &mut line_provenance, tags, tag_start);
                if color {
                    provenance::appearance_if::<MAPPED>(
                        &mut headline,
                        &mut line_provenance,
                        "\x1b[0m",
                    );
                }
            }
            provenance::hidden_if::<MAPPED>(
                &mut line_provenance,
                headline.len(),
                tag_start + tags.len()..offset + line.len(),
            );
            if let Some(fold) = heading.fold {
                provenance::decoration_if::<MAPPED>(
                    &mut headline,
                    &mut line_provenance,
                    fold.mark(),
                );
            }
            (headline, true)
        } else if let Some(drawer) = drawer {
            let mut text = render_drawer_line::<MAPPED>(
                line,
                offset,
                *drawer,
                color,
                &labels,
                &mut drawn,
                &mut line_provenance,
            );
            if folded_lines.binary_search(&offset).is_ok() {
                provenance::decoration_if::<MAPPED>(
                    &mut text,
                    &mut line_provenance,
                    Fold::Drawer.mark(),
                );
            }
            (text, false)
        } else if in_latex {
            style = ORG_LATEX_COLOR.ansi;
            (
                latex::environment_line(line, layout.decorations.is_plain()),
                true,
            )
        } else if starts_ascii_ci(trimmed, "#+results:")
            || show_drawers && trimmed.starts_with("#+")
        {
            let mut body = String::new();
            provenance::copy_if::<MAPPED>(&mut body, &mut line_provenance, line, offset);
            (body, false)
        } else if line.starts_with("#+") {
            let count = paragraph.flush(
                &mut out,
                &mut source_first_lines,
                &mut source_lines,
                &mut provenance,
                fill_width,
            );
            row += count;
            offset = line_end;
            continue;
        } else {
            let body_line = &line[..line.len() - break_marker];
            line_provenance.clear();
            let (body, display) = org_text_with_display_math_mapped::<MAPPED>(
                body_line,
                line_offset,
                layout.markdown,
                inline,
                color,
                &labels,
                &mut math,
                &mut links,
                &mut drawn,
                &mut line_provenance,
            );
            if display {
                // Display math gets its own row: end the paragraph before it
                // now, and the one containing it at the fragment's last line.
                row += paragraph.flush(
                    &mut out,
                    &mut source_first_lines,
                    &mut source_lines,
                    &mut provenance,
                    fill_width,
                );
                display_pending = true;
            }
            // An escaped Markdown line is literal text: drop the escape and
            // do not turn a leading `*`, `-` or `+` into a bullet.
            if layout.markdown && trimmed.starts_with(crate::document::MARKDOWN_PROSE_ESCAPE) {
                (body, false)
            } else {
                // Only a source list item gets a bullet glyph: a code span
                // holding `- ` at the start of a line is text. Plain rows
                // keep the bullet as typed.
                let bullet =
                    !layout.decorations.is_plain() && list_marker(line, layout.markdown).is_some();
                (
                    if bullet {
                        {
                            let mut body = body;
                            prettify_list_bullet(
                                &mut body,
                                color,
                                &[("- ", "–"), ("+ ", "➤"), ("* ", "•")],
                                &mut line_provenance,
                            );
                            body
                        }
                    } else {
                        body
                    },
                    false,
                )
            }
        };
        if starts_ascii_ci(trimmed, "#+results:") || show_drawers && trimmed.starts_with("#+") {
            style = faces::ORG_META_LINE.ansi;
        } else if line.trim_start().starts_with("# ") || line.trim() == "#" {
            style = ORG_COMMENT_COLOR.ansi;
        } else if line.starts_with(": ") {
            style = faces::ORG_CODE.ansi;
        }
        if text.trim().is_empty() {
            if link_range.is_some() && !layout.decorations.is_plain() {
                offset = line_end;
                continue;
            }
            let count = paragraph.flush(
                &mut out,
                &mut source_first_lines,
                &mut source_lines,
                &mut provenance,
                fill_width,
            );
            row += count;
            blank_count += 1;
            if blank_count <= 1 && !out.is_empty() {
                line_provenance.clear();
                provenance::blank_if::<MAPPED>(
                    &mut line_provenance,
                    0,
                    offset..offset + line.len(),
                );
                push_formatted::<MAPPED, KEEP_CLASSIFIED>(
                    &mut out,
                    &mut heading_rows,
                    "",
                    fill_width,
                    false,
                    false,
                    "",
                    None,
                    FormattedPlacement::Left,
                    Some((
                        source,
                        &line_provenance,
                        &mut provenance,
                        Some(FormattedRecipe {
                            joined: &mut paragraph.joined,
                            layout: &mut paragraph.layout,
                            prefix: 0,
                        }),
                    )),
                );
                source_first_lines.push(Some(source_line));
                source_lines.push(Some(source_line));
                row += 1;
            }
        } else {
            last_visible_was_table = false;
            blank_count = 0;
            let list_marker = list_marker(line, layout.markdown);
            // Markdown lets an unindented line continue an item lazily. In
            // Org a line indented less than the item's text ends the item,
            // and an indented keyword, fixed-width line or rule is never
            // item text.
            let list_continuation = list_marker.is_none()
                && !preserve
                && style.is_empty()
                && drawer.is_none()
                && !text.starts_with('|')
                && !text.starts_with('>')
                && !text.starts_with("---")
                && (layout.markdown
                    || !(trimmed.starts_with("#+")
                        || trimmed.starts_with(": ")
                        || trimmed == ":"
                        || trimmed.starts_with("-----")))
                && paragraph.list_continuation_indent.is_some_and(|needed| {
                    let leading = line.bytes().take_while(|byte| *byte == b' ').count();
                    leading >= needed || layout.markdown && leading == 0
                });
            let hard_break = break_marker > 0 || layout.markdown && line.ends_with("  ");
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
                    &mut provenance,
                    fill_width,
                );
                if folded_lines.binary_search(&offset).is_ok() {
                    provenance::decoration_if::<MAPPED>(
                        &mut text,
                        &mut line_provenance,
                        Fold::Subtree.mark(),
                    );
                }
                paragraph.append_mapped(
                    &text,
                    source,
                    source_line,
                    layout.body_indent(current_level) + source_indent,
                    &line_provenance,
                );
                paragraph.list_continuation_indent = Some(continuation_indent);
                if hard_break {
                    row += paragraph.flush(
                        &mut out,
                        &mut source_first_lines,
                        &mut source_lines,
                        &mut provenance,
                        fill_width,
                    );
                    // The item goes on after a hard break: its next line
                    // starts a row at the item's text column.
                    paragraph.list_continuation_indent = Some(continuation_indent);
                }
            } else if list_continuation {
                let needed = paragraph.list_continuation_indent.unwrap_or(0);
                paragraph.append_mapped(
                    &text,
                    source,
                    source_line,
                    layout.body_indent(current_level) + needed,
                    &line_provenance,
                );
                if hard_break {
                    row += paragraph.flush(
                        &mut out,
                        &mut source_first_lines,
                        &mut source_lines,
                        &mut provenance,
                        fill_width,
                    );
                    paragraph.list_continuation_indent = Some(needed);
                }
            } else if normal_paragraph {
                if paragraph.list_continuation_indent.is_some() {
                    row += paragraph.flush(
                        &mut out,
                        &mut source_first_lines,
                        &mut source_lines,
                        &mut provenance,
                        fill_width,
                    );
                }
                paragraph.append_mapped(
                    &text,
                    source,
                    source_line,
                    layout.body_indent(current_level),
                    &line_provenance,
                );
                if break_marker > 0 || layout.markdown && line.ends_with("  ") {
                    let count = paragraph.flush(
                        &mut out,
                        &mut source_first_lines,
                        &mut source_lines,
                        &mut provenance,
                        fill_width,
                    );
                    row += count;
                }
            } else {
                let count = paragraph.flush(
                    &mut out,
                    &mut source_first_lines,
                    &mut source_lines,
                    &mut provenance,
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
                    let indent = if literal_row {
                        0
                    } else {
                        layout.body_indent(current_level)
                    };
                    {
                        for run in &mut line_provenance {
                            run.rendered.start += indent;
                            run.rendered.end += indent;
                        }
                    }
                    if MAPPED && indent > 0 {
                        line_provenance.insert(
                            0,
                            provenance::Run {
                                kind: provenance::Kind::Decoration,
                                rendered: 0..indent,
                                source: 0..0,
                            },
                        );
                    }
                    " ".repeat(indent) + &text
                };
                let line_width = if literal_row || is_heading || drawer.is_some() || in_latex {
                    width
                } else {
                    fill_width
                };
                // A wrapped Markdown quote line keeps its `>` markers on
                // every row.
                let hang = if let Some(end) = title_offset {
                    Hang::Under(&indented[..end])
                } else if layout.markdown
                    && !preserve
                    && style.is_empty()
                    && drawer.is_none()
                    && indented.trim_start().starts_with('>')
                {
                    Hang::Quote
                } else {
                    Hang::Marker
                };
                let count = push_formatted_hung::<MAPPED, KEEP_CLASSIFIED>(
                    &mut out,
                    &mut heading_rows,
                    &indented,
                    line_width,
                    preserve && title_offset.is_none(),
                    color,
                    style,
                    hang,
                    FormattedPlacement::Left,
                    Some((
                        source,
                        &line_provenance,
                        &mut provenance,
                        Some(FormattedRecipe {
                            joined: &mut paragraph.joined,
                            layout: &mut paragraph.layout,
                            prefix: if literal_row || is_heading {
                                0
                            } else {
                                layout.body_indent(current_level)
                            },
                        }),
                    )),
                );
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
        &mut provenance,
        fill_width,
    );
    if let Some(index) = active_code_span {
        code_blocks[index].end_row = row;
        code_blocks[index].end_byte = source.len();
    }
    // End with exactly one newline, in place: the text is the whole
    // document, so a copy or a line count per use would scan it again.
    out.truncate(out.trim_end_matches('\n').len());
    if out.is_empty() && source_lines.is_empty() {
        push_source_free_row::<MAPPED, KEEP_CLASSIFIED>(
            &mut out,
            &mut provenance,
            &mut paragraph.layout,
            source,
        );
    } else {
        out.push('\n');
    }
    paragraph.layout.trim(out.len());
    let lines = out.bytes().filter(|byte| *byte == b'\n').count();
    source_first_lines.resize(lines, None);
    source_lines.resize(lines, None);
    RenderOutput {
        conversion_layout: paragraph.layout,
        text: out,
        headings: rendered_headings,
        source_first_lines,
        source_lines,
        provenance,
        map_revision: None,
        map_layout: 0,
        #[cfg(test)]
        recipe_index_layout: None,
        #[cfg(test)]
        recipe_source_complete: false,
        code_blocks,
        fallback: None,
        drawn,
        owned_targets: Vec::new(),
        index: RowIndex::default(),
        row_face_spans: Vec::new(),
        row_face_rows: Vec::new(),
        row_action_spans: Vec::new(),
        row_action_rows: Vec::new(),
    }
}

pub(crate) fn render(source: &str, width: usize, color: bool) -> String {
    render_view(source, width, color, &Folds::new(), false).text
}

pub(crate) fn document_title(source: &str) -> Option<String> {
    crate::org_scan::structure(source)
        .filter(|line| line.kind == crate::org_scan::LineKind::Text)
        .find_map(|line| {
            let trimmed = line.text.trim_start();
            if !trimmed.starts_with('#') {
                return None;
            }
            let (keyword, value) = trimmed.trim_end().split_once(':')?;
            (keyword.eq_ignore_ascii_case("#+title") && !value.trim().is_empty())
                .then(|| value.trim().to_owned())
        })
}

/// Renders an Org title's inline markup (links show their label, emphasis
/// markers show or hide as in the view) as plain text on one line. A leading word keeps the renderer
/// from reading a title such as `* x` or `- x` as a heading or list item.
///
/// This is the one display form of a heading title: the breadcrumb, the
/// outline's heading search and hover path, the mark picker's context and
/// the document title all label a title with it. A title with no character
/// that can start markup is returned as it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TitleLink {
    pub(crate) plain: std::ops::Range<usize>,
    pub(crate) target: String,
    pub(crate) offset: usize,
}

/// The existing title converter also records its own link labels. These facts
/// are preparation data, independent of viewport wrapping and header fitting.
type PreparedTitle<'a> = (Cow<'a, str>, Option<std::sync::Arc<[TitleLink]>>);

pub(crate) fn title_label(
    title: &str,
    base: usize,
) -> (Cow<'_, str>, Option<std::sync::Arc<[TitleLink]>>) {
    title_label_with_links(title, base, true, LiteralView::NONE, &mut || Ok(()))
        .expect("uncancelled title")
}

pub(crate) fn title_label_checked<'a>(
    title: &'a str,
    base: usize,
    literals: LiteralView<'_>,
    check: &mut impl FnMut() -> Result<(), String>,
) -> Result<PreparedTitle<'a>, String> {
    title_label_with_links(title, base, true, literals, check)
}

pub(crate) fn plain_title_text(title: &str) -> Cow<'_, str> {
    title_label_with_links(title, 0, false, LiteralView::NONE, &mut || Ok(()))
        .expect("uncancelled title")
        .0
}

fn title_label_with_links<'a>(
    title: &'a str,
    base: usize,
    record: bool,
    literals: LiteralView<'_>,
    check: &mut impl FnMut() -> Result<(), String>,
) -> Result<PreparedTitle<'a>, String> {
    check()?;
    const MARKUP: &[char] = &[
        '[', '<', '*', '/', '_', '=', '~', '+', '\\', '$', '^', '@', '{',
    ];
    let linked = record && (title.contains("[[") || title.contains("://"));
    if !title.contains(MARKUP) && !linked {
        return Ok((Cow::Borrowed(title), None));
    }
    let input = format!("x {title}");
    let width = title.len() + 80;
    let mapped_literals = crate::document::Literals::new(
        literals
            .intersecting(base..base + title.len())
            .map(|span| {
                check()?;
                Ok(crate::document::LiteralSpan {
                    start: span.start - base + 2,
                    end: span.end - base + 2,
                    kind: span.kind,
                })
            })
            .collect::<Result<Vec<_>, String>>()?,
    );
    let mut rendered = render_view_with_layout(
        &input,
        width,
        linked,
        &Folds::new(),
        false,
        ParagraphLayout {
            fill_column: width,
            markdown: false,
            keywords: None,
            headings: HeadingDisplay::default(),
            decorations: Default::default(),
        },
        mapped_literals.view(0..input.len()),
    );
    check()?;
    rendered.index_rows();
    let mut text = String::new();
    let mut links = Vec::new();
    for row in 0..rendered.row_count() {
        check()?;
        let plain = rendered.plain_row(row);
        let trimmed = plain.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !text.is_empty() {
            text.push(' ');
        }
        let shift = text.len();
        let leading = plain.len() - plain.trim_start().len();
        text.push_str(trimmed);
        for hit in rendered.links_on(row) {
            check()?;
            let start = hit.plain.0.max(leading);
            let end = hit.plain.1.min(leading + trimmed.len());
            if start < end && hit.drawn.target.0 >= 2 {
                links.push(TitleLink {
                    plain: shift + start - leading..shift + end - leading,
                    target: hit.drawn.target_text(&input),
                    offset: base + hit.drawn.target.0 - 2,
                });
            }
        }
    }
    let remainder = text.strip_prefix('x').map_or(text.as_str(), str::trim);
    let removed = remainder.as_ptr() as usize - text.as_ptr() as usize;
    for link in &mut links {
        check()?;
        link.plain =
            link.plain.start.saturating_sub(removed)..link.plain.end.saturating_sub(removed);
    }
    Ok((
        Cow::Owned(remainder.to_owned()),
        (!links.is_empty()).then(|| links.into()),
    ))
}

#[cfg(test)]
mod title_link_tests {
    #[test]
    fn title_links_reuse_display_conversion_and_source_targets() {
        for raw in [
            "Prefix :: [[file:a.org][子 *bold*]] [[file:b.org][same]]",
            " [[file:a.org][first\nsecond]] ",
            "[[file:a.org]] and https://example.org/path",
            "[[#anchor][é]] _tail_",
        ] {
            let (label, links) = super::title_label(raw, 123);
            assert_eq!(label, super::plain_title_text(raw));
            let links = links.unwrap();
            assert!(links
                .windows(2)
                .all(|pair| pair[0].plain.end <= pair[1].plain.start));
            for link in links.iter() {
                assert!(!label[link.plain.clone()].is_empty());
                assert_eq!(
                    &raw[link.offset - 123..link.offset - 123 + link.target.len()],
                    link.target
                );
            }
        }
        assert!(super::title_label("ordinary title", 0).1.is_none());
    }
}

#[cfg(test)]
pub(crate) fn render_document(
    source: &str,
    literals: LiteralView<'_>,
    path: &Path,
    layout: ParagraphLayout,
    width: usize,
    color: bool,
) -> String {
    render_document_named(source, literals, path, None, layout, width, color)
}

pub(crate) fn render_document_named(
    source: &str,
    literals: LiteralView<'_>,
    path: &Path,
    name: Option<&str>,
    layout: ParagraphLayout,
    width: usize,
    color: bool,
) -> String {
    let title = document_title(source);
    let filename = name
        .map(str::to_owned)
        .unwrap_or_else(|| display_path(path));
    let body =
        render_view_with_layout(source, width, color, &Folds::new(), false, layout, literals).text;
    // Plain text of standard input has no file to name: no `*stdin*` line.
    if layout.decorations.is_plain() && crate::paths::is_stdin_buffer(path) {
        return match title {
            Some(title) => format!("{title}\n\n{body}"),
            None => body,
        };
    }
    match (color, title) {
        (true, Some(title)) => format!(
            "{}{title}\x1b[0m\n{}{filename}\x1b[0m\n\n{}",
            faces::DOCUMENT_HEADER_TITLE,
            faces::DOCUMENT_HEADER_FILE,
            body
        ),
        (false, Some(title)) => format!("{title}\n{filename}\n\n{body}"),
        (true, None) => format!(
            "{}{filename}\x1b[0m\n\n{}",
            faces::DOCUMENT_HEADER_FILE,
            body
        ),
        (false, None) => format!("{filename}\n\n{body}"),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn outline_rows_share_renderer_literals_width_and_id_style() {
        use super::{outline_rows, Decorations, KeywordMarkers, OutlineRow, TodoKeywords};
        use crate::document::{LiteralKind, LiteralSpan, Literals};

        let source = "* TODO *x*\n";
        let literal_start = source.find("*x*").unwrap();
        let literals = Literals::new(vec![LiteralSpan {
            start: literal_start,
            end: literal_start + "*x*".len(),
            kind: LiteralKind::Text,
        }]);
        let todo = TodoKeywords::scan(source);
        let rows = outline_rows(
            source,
            literals.view(0..source.len()),
            &todo,
            std::iter::once(OutlineRow {
                offset: 0,
                level: 1,
                id: Some("node"),
                title_cut: None,
            }),
            super::render_width(12),
            true,
            Decorations::Terminal,
            KeywordMarkers::Off,
            Some("\x1b[35m"),
        );

        assert_eq!(rows.offsets, [0]);
        assert_eq!(rows.levels, [1]);
        let row = rows.lines.first().unwrap();
        let plain = ov_text::strip_ansi(row);
        assert!(plain.contains("*x*"), "{plain:?}");
        assert!(plain.ends_with("  [node]"), "{plain:?}");
    }

    /// A title cut leaves keyword, priority and tags in the row, drops the
    /// literal spans inside the cut and moves those after it with the text.
    #[test]
    fn outline_rows_leave_out_the_title_cut() {
        use super::{outline_rows, Decorations, KeywordMarkers, OutlineRow, TodoKeywords};
        use crate::document::{LiteralKind, LiteralSpan, Literals};

        let source = "* TODO [#A] *x* :: beta *y* :tag:\n";
        let span = |text: &str| {
            let start = source.find(text).unwrap();
            LiteralSpan {
                start,
                end: start + text.len(),
                kind: LiteralKind::Text,
            }
        };
        let literals = Literals::new(vec![span("*x*"), span("*y*")]);
        let facts = crate::document::structure::SourceFacts::build_with_literals(
            source,
            literals.view(0..source.len()),
            None,
        )
        .unwrap();
        let heading = &facts.headings[0];
        assert_eq!(heading.main.as_ref().unwrap().label, "*x*");
        let cut = heading.title_cut().unwrap();
        assert_eq!(&source[cut.clone()], " :: beta *y*");
        let todo = TodoKeywords::scan(source);
        let rows = outline_rows(
            source,
            literals.view(0..source.len()),
            &todo,
            std::iter::once(OutlineRow {
                offset: 0,
                level: 1,
                id: None,
                title_cut: Some((cut.start, cut.end)),
            }),
            super::render_width(60),
            false,
            Decorations::Terminal,
            KeywordMarkers::Off,
            None,
        );
        let plain = ov_text::strip_ansi(&rows.lines[0]);
        assert!(plain.contains("TODO"), "{plain:?}");
        assert!(plain.contains("*x*"), "{plain:?}");
        assert!(plain.contains("tag"), "{plain:?}");
        assert!(!plain.contains("beta"), "{plain:?}");
        assert!(!plain.contains("*y*"), "{plain:?}");
    }

    #[test]
    fn renderer_window_width_keeps_the_shared_narrow_floor() {
        assert_eq!(super::MIN_WINDOW_COLUMNS_FLOOR, 4);
        assert_eq!(super::render_width(0), 3);
        assert_eq!(super::render_width(1), 3);
        assert_eq!(super::render_width(4), 3);
        assert_eq!(super::render_width(100), 99);
    }

    #[test]
    fn todo_keywords_read_every_declaration_form_once() {
        use super::TodoKeywords;
        use std::borrow::Cow;
        // No declaration borrows the built-in table.
        let plain = TodoKeywords::scan("* TODO a\n#+title: x\nbody # not\n");
        assert!(matches!(plain, Cow::Borrowed(_)));
        assert_eq!(plain.kind("TODO"), Some(false));
        assert_eq!(plain.kind("CANCELLED"), Some(true));
        assert_eq!(plain.kind("NEXT"), None);
        let source = "#+TODO: NEXT(n) WAIT(w@/!) | FIXED(f)\n#+seq_todo: OPEN SHUT\n#+TYP_TODO: BUG | CLOSED\n #+TODO: INDENTED\n* x\n#+TODO: LATE |\n";
        let keywords = TodoKeywords::scan(source);
        for (word, kind) in [
            ("NEXT", Some(false)),
            ("WAIT", Some(false)),
            ("FIXED", Some(true)),
            // Without a bar the last word is done.
            ("OPEN", Some(false)),
            ("SHUT", Some(true)),
            ("BUG", Some(false)),
            ("CLOSED", Some(true)),
            // A declaration anywhere counts; an indented one does not.
            ("LATE", Some(true)),
            ("INDENTED", None),
            ("NEXT(n)", None),
        ] {
            assert_eq!(keywords.kind(word), kind, "{word}");
        }
        let (active, done) = keywords.parse_lists();
        assert_eq!(
            active,
            ["TODO", "STARTED", "WAITING", "NEXT", "WAIT", "OPEN", "BUG"]
        );
        assert_eq!(
            done,
            ["DONE", "CANCELLED", "FIXED", "SHUT", "CLOSED", "LATE"]
        );
        // A cancelled scan stops with the worker's error.
        let mut calls = 0;
        let stopped = TodoKeywords::scan_checked(source, &mut || {
            calls += 1;
            Err("cancelled".to_owned())
        });
        assert_eq!(stopped, Err("cancelled".to_owned()));
        assert_eq!(calls, 1);
    }

    #[test]
    fn list_glyph_and_checkbox_preserve_body_correspondence() {
        use super::provenance::{Kind, Run};
        for color in [false, true] {
            let source = "  - [X] café";
            let mut text = source.to_owned();
            let mut runs = vec![Run {
                kind: Kind::Copied,
                rendered: 0..source.len(),
                source: 10..10 + source.len(),
            }];
            super::prettify_list_bullet(&mut text, color, &[("- ", "–")], &mut runs);
            let body = text.find("café").unwrap();
            let copied = runs
                .iter()
                .find(|run| run.kind == Kind::Copied && run.rendered.contains(&body))
                .unwrap();
            assert_eq!(
                copied.boundary(body, false),
                10 + source.find("café").unwrap()
            );
            let bullet = runs
                .iter()
                .find(|run| run.kind == Kind::Replacement)
                .unwrap();
            assert_eq!(bullet.source, 12..13);
            assert_eq!(&text[bullet.rendered.clone()], "–");
            for run in &runs {
                if run.kind == Kind::Copied {
                    assert_eq!(
                        &text[run.rendered.clone()],
                        &source[run.source.start - 10..run.source.end - 10]
                    );
                }
            }
        }
    }

    use super::bare_url_len;
    use super::{render_reference, Decorations, HeadingDisplay, RenderInput};

    #[test]
    fn inline_url_scan_work_is_linear() {
        for n in [256, 4_096, 32_768] {
            for suffix in [")".repeat(n), format!("{}{}", "(".repeat(n), ")".repeat(n))] {
                let text = format!("https://x/{suffix}");
                let mut visited = 0;
                let end = super::bare_url_len_with_work(&text, |bytes| visited += bytes);
                let expected = if suffix.starts_with('(') {
                    text.len()
                } else {
                    10
                };
                assert_eq!(end, Some(expected));
                assert!(
                    visited <= 3 * text.len() + 2,
                    "{n}: {visited} bytes visited"
                );
            }
        }
    }

    #[test]
    fn inline_drawer_date_scan_work_is_linear() {
        for n in [256, 4_096, 32_768] {
            for fragment in ["[", "[<", "[2026-10-23", "[2026-10-23<2026-10-24"] {
                let text = fragment.repeat(n);
                let mut visited = 0;
                let mut out = String::new();
                super::color_dates_with_work_into::<false>(
                    &text,
                    "",
                    &mut out,
                    0,
                    &mut Vec::new(),
                    |bytes| visited += bytes,
                );
                assert_eq!(out, text);
                assert!(
                    visited <= 14 * text.len(),
                    "{fragment:?}, {n}: {visited} bytes visited"
                );
            }
        }
    }

    #[test]
    fn inline_url_trim_matches_original_for_mixed_delimiters() {
        fn reference(text: &str) -> Option<usize> {
            let scheme = if text.starts_with("https://") {
                8
            } else if text.starts_with("http://") {
                7
            } else {
                return None;
            };
            let mut end = text[scheme..]
                .find(|ch: char| ch.is_whitespace() || matches!(ch, '<' | '>' | '"' | '|' | '`'))
                .map_or(text.len(), |at| scheme + at);
            loop {
                let url = &text[..end];
                let trimmed = if let Some(rest) = url.strip_suffix("*/") {
                    rest
                } else if url.ends_with(['.', ',', ';', ':', '!', '?', '\'', '*']) {
                    &url[..url.len() - 1]
                } else if let Some((close, open)) = [(')', '('), (']', '['), ('}', '{')]
                    .into_iter()
                    .find(|(close, _)| url.ends_with(*close))
                {
                    if url.matches(close).count() > url.matches(open).count() {
                        &url[..url.len() - 1]
                    } else {
                        url
                    }
                } else {
                    url
                };
                if trimmed.len() == end {
                    break;
                }
                end = trimmed.len();
            }
            (end > scheme).then_some(end)
        }

        let alphabet = b"()[]{}*/.,";
        for length in 0..=5 {
            for mut value in 0..alphabet.len().pow(length) {
                let mut text = String::from("https://x/界");
                for _ in 0..length {
                    text.push(alphabet[value % alphabet.len()] as char);
                    value /= alphabet.len();
                }
                assert_eq!(bare_url_len(&text), reference(&text), "{text:?}");
            }
        }
    }

    #[test]
    fn inline_drawer_dates_preserve_nested_styles_and_source_offsets() {
        for (text, dates) in [
            (
                "é [2026-10-23 Fri] tail <2026-10-24 Sat>",
                vec!["[2026-10-23 Fri]", "<2026-10-24 Sat>"],
            ),
            (
                "[2026-10-23 [2026-10-24]]",
                vec!["[2026-10-23 [2026-10-24]"],
            ),
            ("[2026-10-23 <2026-10-24>", vec!["<2026-10-24>"]),
            ("<2026-10-23 [2026-10-24]", vec!["[2026-10-24]"]),
            (
                "[bad [2026-10-24]] <2026-10-25>",
                vec!["[2026-10-24]", "<2026-10-25>"],
            ),
        ] {
            let mut out = String::new();
            let mut runs = Vec::new();
            super::color_dates_into::<true>(
                text,
                faces::ORG_PROPERTY_VALUE.ansi,
                &mut out,
                17,
                &mut runs,
            );
            let decoded = drawer_face_chars(&out);
            assert_eq!(decoded.iter().map(|(ch, _)| ch).collect::<String>(), text);
            let date_ranges: Vec<_> = dates
                .iter()
                .map(|date| {
                    let start = text.find(date).unwrap();
                    start..start + date.len()
                })
                .collect();
            for ((at, _), (_, face)) in text.char_indices().zip(decoded) {
                let expected = if date_ranges.iter().any(|range| range.contains(&at)) {
                    faces::ORG_DATE
                } else {
                    faces::ORG_PROPERTY_VALUE
                };
                assert_eq!(face, Some(drawer_style(expected)), "{text:?} at {at}");
            }
            let source = format!("{}{text}", " ".repeat(17));
            assert!(super::conversion::Conversion::validates(
                &out, &runs, &source, 0
            ));
        }
    }

    #[test]
    fn inline_scans_reuse_warm_output_without_allocating() {
        let text = "[2026-10-23 Fri] <2026-10-24 Sat> tail [2026-10-25";
        let url = "https://x/([{}])).,";
        let mut out = String::new();
        let mut runs = Vec::new();
        super::color_dates_into::<true>(text, "", &mut out, 0, &mut runs);
        let expected = out.clone();
        let ((), allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..16 {
                out.clear();
                runs.clear();
                super::color_dates_into::<true>(text, "", &mut out, 0, &mut runs);
                std::hint::black_box(bare_url_len(url));
            }
        });
        assert_eq!(out, expected);
        assert!(super::conversion::Conversion::validates(
            &out, &runs, text, 0
        ));
        assert_eq!(allocations, 0);
    }

    #[test]
    fn bare_url_len_stops_before_trailing_punctuation() {
        fn url(text: &str) -> Option<&str> {
            bare_url_len(text).map(|len| &text[..len])
        }
        assert_eq!(url("https://x.org/a). Next"), Some("https://x.org/a"));
        assert_eq!(url("http://x.org/a_(b)),"), Some("http://x.org/a_(b)"));
        assert_eq!(
            url("https://x.org/?q=1&r=2;"),
            Some("https://x.org/?q=1&r=2")
        );
        assert_eq!(url("https://x.org/a*/"), Some("https://x.org/a"));
        assert_eq!(url("https://x.org/a\">"), Some("https://x.org/a"));
        assert_eq!(url("https://"), None);
        assert_eq!(url("https://."), None);
        assert_eq!(url("ftp://x.org"), None);
    }

    #[test]
    fn mapped_fragment_sink_is_fresh_and_prepared_escape_is_hidden() {
        for base in [0, 17] {
            let line = "  \u{200b}- literal \u{200b} tail";
            let source = format!("{}{}", " ".repeat(base), line);
            let mut math = super::DisplayMath {
                source: &source,
                ranges: &[],
                cursor: 0,
                resume: 0,
            };
            let mut links = super::MultilineLinks {
                source: &source,
                ranges: &[],
                cursor: 0,
            };
            let mut runs = vec![super::provenance::Run {
                kind: super::provenance::Kind::Copied,
                rendered: 0..99,
                source: 0..99,
            }];
            let (text, display) = super::org_text_with_display_math_mapped::<true>(
                line,
                base,
                true,
                super::Markup::new(&[], &[], &[]),
                false,
                &super::StableHashMap::default(),
                &mut math,
                &mut links,
                &mut Vec::new(),
                &mut runs,
            );
            assert!(!display);
            assert_eq!(text, "  - literal \u{200b} tail");
            assert!(super::conversion::Conversion::validates(
                &text, &runs, &source, 0
            ));
            assert!(runs
                .iter()
                .any(|run| run.kind == super::provenance::Kind::Hidden
                    && run.source == (base + 2..base + 5)));
            let (literal, _) = super::org_text_with_display_math_mapped::<true>(
                line,
                base,
                false,
                super::Markup::new(&[], &[], &[]),
                false,
                &super::StableHashMap::default(),
                &mut math,
                &mut links,
                &mut Vec::new(),
                &mut runs,
            );
            assert_eq!(literal, line);
            assert!(super::conversion::Conversion::validates(
                &literal, &runs, &source, 0
            ));
        }
    }

    use super::{
        render, render_document, render_view, render_view_with_layout, visible_width,
        ParagraphLayout,
    };
    use crate::document::LiteralView;
    use crate::folds::{Fold, Folds};
    use crate::mode::{MARKDOWN_MODE, ORG_MODE};
    use crate::paths::{display_home_path, display_path};
    use crate::tui::faces;
    use std::fs;
    use std::path::Path;

    /// `source` rendered plain at 80 columns with the heading `display`.
    fn render_headings(source: &str, display: HeadingDisplay) -> Vec<String> {
        let layout = ParagraphLayout {
            fill_column: 80,
            markdown: false,
            keywords: None,
            headings: display,
            decorations: Default::default(),
        };
        render_view_with_layout(
            source,
            80,
            false,
            &Folds::new(),
            false,
            layout,
            LiteralView::NONE,
        )
        .text
        .lines()
        .map(str::to_owned)
        .collect()
    }

    const KEYWORD_HEADINGS: &str = "#+TODO: NEXT | FIXED\n* TODO a\n** DONE b\n*** STARTED c\n\
         **** WAITING d\n***** CANCELLED e\n* NEXT f\n* FIXED g\n* h\n";

    #[test]
    fn every_heading_has_its_level_bullet_whatever_its_keyword() {
        assert_eq!(
            render_headings(KEYWORD_HEADINGS, HeadingDisplay::default()),
            [
                "{1} TODO a",
                "*{2} DONE b",
                "**{3} STARTED c",
                "***{4} WAITING d",
                "****{5} CANCELLED e",
                "{1} NEXT f",
                "{1} FIXED g",
                "{1} h",
            ]
            .map(super::with_bullets)
        );
    }

    #[test]
    fn level_numbers_follow_the_bullet_only_when_on() {
        let on = HeadingDisplay {
            level_numbers: true,
            ..HeadingDisplay::default()
        };
        let source = "* TODO a\n** b\n*** c\n";
        assert_eq!(
            render_headings(source, on),
            ["{1}₁ TODO a", "*{2}₂ b", "**{3}₃ c"].map(super::with_bullets)
        );
        assert_eq!(
            render_headings(source, HeadingDisplay::default()),
            ["{1} TODO a", "*{2} b", "**{3} c"].map(super::with_bullets)
        );
    }

    #[test]
    fn keyword_markers_show_beside_or_instead_of_the_keyword() {
        use super::KeywordMarkers;
        let display = |keyword_markers| HeadingDisplay {
            keyword_markers,
            ..HeadingDisplay::default()
        };
        assert_eq!(
            render_headings(KEYWORD_HEADINGS, display(KeywordMarkers::Complement)),
            [
                "{1} ☐ TODO a",
                "*{2} ☑ DONE b",
                "**{3} ◧ STARTED c",
                "***{4} ⧗ WAITING d",
                "****{5} ☒ CANCELLED e",
                // A file's own words take the marker of their side.
                "{1} ☐ NEXT f",
                "{1} ☑ FIXED g",
                "{1} h",
            ]
            .map(super::with_bullets)
        );
        assert_eq!(
            render_headings(KEYWORD_HEADINGS, display(KeywordMarkers::Replace)),
            [
                "{1} ☐ a",
                "*{2} ☑ b",
                "**{3} ◧ c",
                "***{4} ⧗ d",
                "****{5} ☒ e",
                "{1} ☐ f",
                "{1} ☑ g",
                "{1} h",
            ]
            .map(super::with_bullets)
        );
        // The marker takes the keyword's face in place of the keyword.
        let replaced = render_view_with_layout(
            "* TODO a\n",
            80,
            true,
            &Folds::new(),
            false,
            ParagraphLayout {
                fill_column: 80,
                markdown: false,
                keywords: None,
                headings: display(KeywordMarkers::Replace),
                decorations: Default::default(),
            },
            LiteralView::NONE,
        )
        .text;
        assert!(
            replaced.contains(&format!("{}☐\x1b[0m", super::todo_style("TODO"))),
            "{replaced:?}"
        );
        // The cycle visits every mode and comes back.
        let mut mode = KeywordMarkers::Off;
        let mut seen = Vec::new();
        for _ in 0..3 {
            mode = mode.next();
            seen.push(mode);
        }
        assert_eq!(
            seen,
            [
                KeywordMarkers::Complement,
                KeywordMarkers::Replace,
                KeywordMarkers::Off
            ]
        );
    }

    #[test]
    fn a_modes_own_keywords_keep_no_marker() {
        let layout = ParagraphLayout {
            headings: HeadingDisplay {
                level_numbers: false,
                keyword_markers: super::KeywordMarkers::Replace,
                ..HeadingDisplay::default()
            },
            ..ParagraphLayout::for_mode(crate::mode::mode_for(Path::new(crate::mode::LOG_PATH)))
        };
        let shown = render_view_with_layout(
            "#+TODO: INFO ERROR | DONE\n* ERROR boom\n* TODO task\n",
            80,
            false,
            &Folds::new(),
            false,
            layout,
            LiteralView::NONE,
        )
        .text;
        let has = |text: &str| shown.contains(&super::with_bullets(text));
        assert!(has("{1} ERROR boom"), "{shown}");
        assert!(has("{1} ☐ task"), "{shown}");
    }

    /// A project root holding the Org corpus and `markdown` at their
    /// repository paths, so a live query block in a note scans the same
    /// files wherever the test executable runs.
    fn corpus_project(markdown: &[(&str, &[u8])]) -> crate::test_fixtures::FixtureDir {
        let mut files = vec![(".git/HEAD", b"".as_slice())];
        files.extend_from_slice(markdown);
        for file in crate::test_fixtures::org_files() {
            files.push(file);
        }
        crate::test_fixtures::FixtureDir::new(&files)
    }

    /// `--plain` text of `source` read as the file `path`.
    fn plain_print(source: &str, path: impl AsRef<Path>, width: usize) -> String {
        use super::Decorations;
        let path = path.as_ref();
        let mode = crate::mode::mode_for(path);
        let document = crate::document::OutlineDocument::from_source(mode, source, path);
        mode.render_preview(&document, path, width, false, Decorations::Plain)
    }

    #[test]
    fn plain_print_has_none_of_the_terminal_decorations() {
        let markdown = [
            crate::test_fixtures::fixture!("README.md"),
            crate::test_fixtures::fixture!("AGENTS.md"),
            crate::test_fixtures::fixture!("crates/ov-render/README.md"),
            crate::test_fixtures::fixture!("docs/performance-review-2026-09-26.md"),
            crate::test_fixtures::fixture!("docs/viewport-performance-2026-09-26.md"),
            crate::test_fixtures::fixture!("examples/markdown/literals.md"),
            crate::test_fixtures::fixture!("notes/file-picker-regression-2026-09-28.md"),
        ];
        let project = corpus_project(&markdown);
        let org = crate::test_fixtures::org_files();
        let mut checked = 0;
        for (path, bytes) in markdown.into_iter().chain(org) {
            let Ok(source) = std::str::from_utf8(bytes) else {
                continue;
            };
            for width in [100, 54] {
                let shown = plain_print(source, project.path().join(path), width);
                // A glyph the file itself contains is its text, not a
                // decoration.
                let decoration = |ch: char| {
                    matches!(
                        ch,
                        '\u{2500}'..='\u{257F}' | '↪' | '○' | '●' | '◉' | '◦' | '·'
                    ) && !source.contains(ch)
                };
                assert_eq!(
                    shown.chars().find(|ch| decoration(*ch)),
                    None,
                    "{path} at {width}"
                );
            }
            checked += 1;
        }
        assert!(checked > 100, "{checked}");
    }

    #[test]
    fn plain_print_shows_stars_blocks_and_tables_as_org_writes_them() {
        let source = "* TODO One :tag:\n** Two\nbody\n| a | b |\n|---+---|\n| 1 | 22 |\n\
            #+begin_src sh -n\necho a [[x]] | long long long long long long long long long long \
            long long long long long long long long\n#+end_src\n\
            #+begin_quote\nquoted\n#+end_quote\n";
        let shown = plain_print(source, "t.org", 40);
        assert!(shown.contains("\n* TODO One  :tag:\n"), "{shown}");
        assert!(shown.contains("\n** Two\n"), "{shown}");
        assert!(shown.contains("| a | b  |\n"), "{shown}");
        assert!(shown.contains("|---+----|\n"), "{shown}");
        assert!(shown.contains("#+begin_src sh -n\n"), "{shown}");
        assert!(shown.contains("#+end_src\n"), "{shown}");
        assert!(shown.contains("#+begin_quote\n"), "{shown}");
        // Block lines are not wrapped and not reworked.
        assert!(
            shown.contains("echo a [[x]] | long long long long long long long long long long long"),
            "{shown}"
        );
        let agents = plain_print(
            std::str::from_utf8(crate::test_fixtures::fixture!("AGENTS.md").1).unwrap(),
            "AGENTS.md",
            100,
        );
        assert!(
            agents.contains("\n#+begin_src sh\ncargo fmt --check\nscripts/guarded-cargo test"),
            "{agents}"
        );
    }

    /// The `--plain` rows of an Org `source`.
    fn plain_org_rows(source: &str) -> super::RenderOutput {
        use super::Decorations;
        let layout =
            super::ParagraphLayout::for_mode(&ORG_MODE).with_decorations(Decorations::Plain);
        render_view_with_layout(
            source,
            100,
            false,
            &Folds::new(),
            false,
            layout,
            super::LiteralView::NONE,
        )
    }

    fn leading_spaces(line: &str) -> usize {
        line.len() - line.trim_start_matches(' ').len()
    }

    #[test]
    fn plain_print_ignores_width_when_tables_fit_the_structural_floor() {
        let markdown = [
            crate::test_fixtures::fixture!("README.md"),
            crate::test_fixtures::fixture!("AGENTS.md"),
            crate::test_fixtures::fixture!("docs/performance-review-2026-09-26.md"),
        ];
        let project = corpus_project(&markdown);
        let org = crate::test_fixtures::org_files();
        for (path, bytes) in markdown.into_iter().chain(org) {
            let Ok(source) = std::str::from_utf8(bytes) else {
                continue;
            };
            let path_in_project = project.path().join(path);
            assert_eq!(
                plain_print(source, &path_in_project, 300),
                plain_print(source, &path_in_project, 10_000),
                "{path}"
            );
        }
    }

    /// The plain rows of Markdown `source` projected with `escapes`.
    fn plain_markdown_rows(source: &str, escapes: crate::document::Escapes) -> String {
        let document = crate::document::OutlineDocument::from_source_with(
            &MARKDOWN_MODE,
            source,
            std::path::Path::new("n.md"),
            escapes,
        );
        render_view_with_layout(
            &document,
            100,
            false,
            &Folds::new(),
            false,
            super::ParagraphLayout::for_mode(&MARKDOWN_MODE)
                .with_decorations(super::Decorations::Plain),
            document.literals().view(0..document.len()),
        )
        .text
    }

    #[test]
    fn plain_prints_markdown_escapes_as_typed() {
        use crate::document::Escapes;
        let source = "a \\*lit\\* b \\\\ c\n\n\\* x\n\n1\\. y\n\n# H \\*t\\*\n";
        let typed = plain_markdown_rows(source, Escapes::Typed);
        for line in ["a \\*lit\\* b \\\\ c", "\\* x", "1\\. y", "* H \\*t\\*"] {
            assert!(typed.lines().any(|row| row == line), "{line}: {typed}");
        }
        // The viewer and coloured output still drop the backslash.
        let dropped = plain_markdown_rows(source, Escapes::Dropped);
        assert!(dropped.contains("a *lit* b \\ c"), "{dropped}");
    }

    /// The backslash escapes of Markdown `source` outside code: a
    /// backslash before ASCII punctuation, after an even run of backslashes.
    fn markdown_escapes(source: &str) -> Vec<String> {
        let mut found = Vec::new();
        let mut fence = false;
        for line in source.lines() {
            if line.trim_start().starts_with("```") || line.trim_start().starts_with("~~~") {
                fence = !fence;
                continue;
            }
            if fence {
                continue;
            }
            let bytes = line.as_bytes();
            let (mut at, mut code) = (0, false);
            while at < bytes.len() {
                match bytes[at] {
                    b'`' => code = !code,
                    b'\\' if !code && bytes.get(at + 1).is_some_and(u8::is_ascii_punctuation) => {
                        found.push(line[at..at + 2].to_owned());
                        at += 1;
                    }
                    _ => {}
                }
                at += 1;
            }
        }
        found
    }

    #[test]
    fn plain_keeps_every_markdown_escape_of_the_corpus() {
        use crate::document::Escapes;
        let markdown = [
            crate::test_fixtures::fixture!("README.md"),
            crate::test_fixtures::fixture!("AGENTS.md"),
            crate::test_fixtures::fixture!("crates/ov-render/README.md"),
            crate::test_fixtures::fixture!("docs/performance-review-2026-09-26.md"),
            crate::test_fixtures::fixture!("docs/viewport-performance-2026-09-26.md"),
            crate::test_fixtures::fixture!("examples/commits/commits.md"),
            crate::test_fixtures::fixture!("examples/markdown/literals.md"),
            crate::test_fixtures::fixture!("notes/file-picker-regression-2026-09-28.md"),
            crate::test_fixtures::fixture!("tests/corpus/agents-guide.md"),
        ];
        let mut total = 0;
        for (path, bytes) in markdown {
            let source = std::str::from_utf8(bytes).unwrap();
            let plain = plain_markdown_rows(source, Escapes::Typed);
            let mut escapes = markdown_escapes(source);
            escapes.sort();
            for escape in escapes.chunk_by(|a, b| a == b) {
                let count = escape.len();
                total += count;
                assert!(
                    plain.matches(escape[0].as_str()).count() >= count,
                    "{path}: {} lost in plain",
                    escape[0]
                );
            }
        }
        assert!(total > 0, "the corpus holds no escape to check");
    }

    #[test]
    fn plain_rows_are_single_source_lines_without_depth_indent() {
        let mut tables = 0;
        for (path, bytes) in crate::test_fixtures::org_files() {
            let Ok(source) = std::str::from_utf8(bytes) else {
                continue;
            };
            let view = plain_org_rows(source);
            let source_lines: Vec<&str> = source.lines().collect();
            let rows: Vec<&str> = view.text.lines().collect();
            let mut previous = None;
            let mut in_block = false;
            let mut table_width = None;
            for (row, text) in rows.iter().enumerate() {
                let first = view.source_first_lines[row];
                let last = view.source_lines[row];
                assert_eq!(first, last, "{path}: row {row} {text:?} spans lines");
                if let Some(line) = first {
                    assert_ne!(
                        previous,
                        Some(line),
                        "{path}: source line {line} wrapped onto row {row} {text:?}"
                    );
                    previous = Some(line);
                    let source_line = source_lines[line - 1];
                    if super::list_marker(source_line, false).is_some() {
                        let typed = source_line.trim_start();
                        let bullet = &typed[..typed.find(' ').unwrap_or(typed.len())];
                        assert!(
                            text.trim_start().starts_with(bullet),
                            "{path}: row {row} {text:?} lost the bullet of {source_line:?}"
                        );
                    }
                    assert!(
                        leading_spaces(text) <= leading_spaces(source_line),
                        "{path}: row {row} {text:?} is indented past {source_line:?}"
                    );
                }
                let trimmed = text.trim_start();
                let starts = |prefix: &str| {
                    trimmed
                        .get(..prefix.len())
                        .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
                };
                if starts("#+begin_") {
                    in_block = true;
                } else if starts("#+end_") {
                    in_block = false;
                }
                if !in_block && first.is_some() && text.starts_with('|') && text.ends_with('|') {
                    let width = visible_width(text);
                    assert_eq!(
                        *table_width.get_or_insert(width),
                        width,
                        "{path}: row {row} {text:?} is not aligned"
                    );
                    tables += 1;
                } else {
                    table_width = None;
                }
            }
        }
        assert!(tables > 100, "{tables}");
    }

    #[test]
    fn plain_keeps_the_nesting_of_a_source_and_drops_the_depth_indent() {
        let source = "*** Three\nbody line one\nbody line two\n- item one\n  continued\n  - nested\n    deeper\n1. ordered\n   more\n";
        let shown = plain_org_rows(source).text;
        assert_eq!(
            shown,
            "*** Three\nbody line one\nbody line two\n- item one\n  continued\n  - nested\n    deeper\n1. ordered\n   more\n"
        );
    }

    #[test]
    fn plain_list_items_keep_the_bullet_as_typed() {
        let source = "* H\n- dash\n+ plus\n  * star\n1. dot\n2) paren\n- [ ] box\n- term :: d\n";
        assert_eq!(plain_org_rows(source).text, source);
    }

    #[test]
    fn a_code_span_holding_a_dash_is_never_a_bullet() {
        let markdown = MARKDOWN_MODE.prepare("`- x` and more\n\n- real\n\n`+ y`\n", None);
        for decorations in [super::Decorations::Terminal, super::Decorations::Plain] {
            let text = render_view_with_layout(
                &markdown,
                80,
                false,
                &Folds::new(),
                false,
                ParagraphLayout::for_mode(&MARKDOWN_MODE).with_decorations(decorations),
                markdown.literal_view(),
            )
            .text;
            // Plain keeps the backticks; the viewer hides them.
            let (dash, plus) = if decorations.is_plain() {
                ("`- x` and more", "`+ y`")
            } else {
                ("- x and more", "+ y")
            };
            assert!(text.contains(dash), "{}: {text}", decorations.is_plain());
            assert!(text.contains(plus), "{}: {text}", decorations.is_plain());
            assert!(!text.contains("➤ y"), "{}: {text}", decorations.is_plain());
            let real = if decorations.is_plain() {
                "- real"
            } else {
                "– real"
            };
            assert!(text.contains(real), "{}: {text}", decorations.is_plain());
        }
    }

    #[test]
    fn plain_tables_never_wrap_and_stay_aligned() {
        let long = "word ".repeat(40);
        let source = format!("* H\n| Name | Text |\n|---+---|\n| x | {long}|\n| yy | short |\n");
        let shown = plain_org_rows(&source).text;
        let rows: Vec<&str> = shown.lines().skip(1).collect();
        assert_eq!(rows.len(), 4, "{shown}");
        assert!(rows
            .iter()
            .all(|row| visible_width(row) == visible_width(rows[0])));
        assert!(rows[2].starts_with("| x    | word word"), "{shown}");
        assert!(rows[1].starts_with("|------+-"), "{shown}");
    }

    #[test]
    fn plain_center_blocks_drop_the_centring_and_latex_stays_unicode() {
        let source =
            "* H\n#+begin_center\nMiddle text\n| a | bb |\n|---+----|\n| c | d |\n#+end_center\n\
            Inline $\\sqrt{2}$ and $\\sum_i x_i$.\n";
        let shown = plain_org_rows(source).text;
        assert_eq!(
            shown,
            "* H\nMiddle text\n| a | bb |\n|---+----|\n| c | d  |\nInline √(2) and ∑ᵢxᵢ.\n"
        );
    }

    #[test]
    fn plain_keeps_link_targets_and_anchors() {
        let source = "* H\nSee [[https://example.com/x][the *site*]], [[#here]], [[*Far][far]], \
            [[file:a.org]] and https://bare.example/y.\nAn <<here>> and a <<<radio>>> target \
            with \\[x=1.\\label{eq:one}\\].\n| [[id:org:abc][cell]] | <<in-cell>> |\n\
            ** Head with [[file:h.org][link]]\n";
        let shown = plain_org_rows(source).text;
        assert!(
            shown.contains(
                "See [[https://example.com/x][the *site*]], [[#here]], [[*Far][far]], \
                 [[file:a.org]] and https://bare.example/y.\n"
            ),
            "{shown}"
        );
        assert!(
            shown.contains("An <<here>> and a <<<radio>>> target"),
            "{shown}"
        );
        assert!(shown.contains("\\label{eq:one}"), "{shown}");
        assert!(
            shown.contains("| [[id:org:abc][cell]] | <<in-cell>> |"),
            "{shown}"
        );
        assert!(
            shown.contains("** Head with [[file:h.org][link]]"),
            "{shown}"
        );
        assert!(!shown.contains('🏳'), "{shown}");
        // Coloured rows keep showing labels and the anchor glyph.
        let viewer = render(source, 100, false);
        assert!(
            viewer.contains("the *site*") && viewer.contains('🏳'),
            "{viewer}"
        );
    }

    /// The default corpus is this test build's checkout (or retained snapshot).
    /// Supervised workers can also check live, uncommitted card text without
    /// copying it into their branch or changing the shared fixture owner.
    fn for_plain_org_corpus(mut check: impl FnMut(&str, &str)) {
        if let Some(root) = std::env::var_os("OV_RENDER_TEST_CORPUS_ROOT") {
            let root = std::path::PathBuf::from(root);
            assert!(
                root.is_dir(),
                "missing plain-render corpus: {}",
                root.display()
            );
            for path in crate::org_corpus::files(&root) {
                let bytes = std::fs::read(&path).expect("read live plain-render corpus");
                if let Ok(source) = std::str::from_utf8(&bytes) {
                    let relative = path.strip_prefix(&root).unwrap().to_str().unwrap();
                    check(relative, source);
                }
            }
        } else {
            for (path, bytes) in crate::test_fixtures::org_files() {
                if let Ok(source) = std::str::from_utf8(bytes) {
                    check(path, source);
                }
            }
        }
    }

    /// Drawers are hidden in the plain corpus fixtures, so COMMENT ancestors
    /// and top-level meta entries exclude their complete subtrees. Use the
    /// canonical heading facts; descendants cannot end an ancestor's scope.
    fn plain_corpus_lines(source: &str) -> impl Iterator<Item = &str> {
        let mut hidden_level = None;
        crate::org_scan::lines(source).filter_map(move |line| {
            if let crate::org_scan::LineKind::Heading(heading) = line.kind {
                if hidden_level.is_some_and(|level| heading.level > level) {
                    return None;
                }
                hidden_level = (crate::org_scan::is_comment_title(heading.title)
                    || heading.level == 1 && heading.title == "meta")
                    .then_some(heading.level);
            }
            hidden_level.is_none().then_some(line.text)
        })
    }

    #[test]
    fn plain_keeps_every_link_target_and_anchor_of_the_repository_files() {
        let mut links = 0;
        for_plain_org_corpus(|path, source| {
            let shown = plain_org_rows(source).text;
            let mut in_block = false;
            let mut in_drawer = false;
            for line in plain_corpus_lines(source) {
                let trimmed = line.trim_start().to_ascii_lowercase();
                if trimmed.starts_with("#+begin_") {
                    in_block = true;
                } else if trimmed.starts_with("#+end_") {
                    in_block = false;
                } else if trimmed == ":end:" {
                    in_drawer = false;
                } else if trimmed.starts_with(':')
                    && trimmed.ends_with(':')
                    && !trimmed.contains(' ')
                {
                    in_drawer = true;
                }
                // Text in a drawer, a block, a hidden subtree or in code markup
                // is not shown as an object.
                if in_block
                    || in_drawer
                    || line.contains(['=', '~', '`', '\\'])
                    || trimmed.starts_with('#')
                {
                    continue;
                }
                for piece in line.split("[[").skip(1) {
                    let Some(end) = piece.find("]]") else {
                        continue;
                    };
                    let target = piece[..end].split("][").next().unwrap();
                    if target.is_empty() || target.contains('[') {
                        continue;
                    }
                    assert!(shown.contains(&format!("[[{target}]")), "{path}: {line}");
                    links += 1;
                }
                for piece in line.split("<<").skip(1) {
                    if let Some(end) = piece.find(">>") {
                        let name = piece[..end].trim_start_matches('<');
                        assert!(shown.contains(&format!("<<{name}>>")), "{path}: {line}");
                    }
                }
            }
        });
        assert!(links > 100, "{links}");
    }

    #[test]
    fn plain_keeps_emphasis_code_and_verbatim_markers_as_typed() {
        let typed = "Use =code= and ~cmd~ and *bold* /it/ _u_ +s+ and =a b=.";
        let shown = plain_print(&format!("* H\n{typed}\n"), "a.org", 100);
        assert!(shown.ends_with(&format!("* H\n{typed}\n")), "{shown}");
        // The viewer, with the theme hiding markers, still hides them.
        let viewer = render(&format!("* H\n{typed}\n"), 100, false);
        assert!(viewer.contains("Use code and cmd"), "{viewer}");
        // A Markdown code span keeps its backticks, also at the start of a line.
        let shown = plain_print(
            "# H\nUse `-` and ``a ` b`` and *it*.\n`- x` starts.\n",
            "a.md",
            100,
        );
        assert!(shown.contains("Use `-` and ``a ` b`` and"), "{shown}");
        assert!(shown.contains("\n`- x` starts."), "{shown}");
    }

    #[test]
    fn plain_corpus_visibility_retains_ancestor_scope_and_visible_peers() {
        let source = "preamble\n* meta\n** Child\nhidden meta\n* Visible\n** meta\nvisible nested meta\n** COMMENT\n*bold* hidden text\n*** Child\nhidden child\n** Peer\nvisible peer\n* TODO COMMENT Secret\nhidden keyword\n* COMMENTary\nvisible near match\n";
        assert_eq!(
            plain_corpus_lines(source).collect::<Vec<_>>(),
            [
                "preamble",
                "* Visible",
                "** meta",
                "visible nested meta",
                "** Peer",
                "visible peer",
                "* COMMENTary",
                "visible near match",
            ]
        );
        let shown = plain_org_rows(source).text;
        for text in ["visible nested meta", "visible peer", "visible near match"] {
            assert!(shown.contains(text), "{shown}");
        }
        assert!(!shown.contains("hidden"), "{shown}");
    }

    #[test]
    fn plain_keeps_card_verbatim_spans_in_visible_subtrees() {
        // Org text markup: space PRE; period, semicolon or space POST; neither
        // content border is whitespace. Colons/underscores inside verbatim
        // are literal. These examples must not need spelling changes to pass.
        for (paragraph, marked) in [
            (
                "Verdict: land =7ae89e65=. No new defects found.",
                "=7ae89e65=",
            ),
            (
                "Verdict: =496d99f6= land. No defects found; ...",
                "=496d99f6=",
            ),
            ("Before\nbuild at =69762e1a=; more.", "=69762e1a="),
            (
                "The shared =outline_tree::fold_children= keeps\nits scope.",
                "=outline_tree::fold_children=",
            ),
        ] {
            assert_card_verbatim_visibility(paragraph, marked, 3);
        }
    }

    fn assert_card_verbatim_visibility(paragraph: &str, marked: &str, depth: usize) {
        let visible = format!("* Heading\nHeading body.\n\n{paragraph}\n");
        assert!(
            parse_shape(&visible).iter().any(|&(kind, start, end)| {
                kind == orgize::SyntaxKind::VERBATIM && &visible[start..end] == marked
            }),
            "{visible}"
        );
        let shown = plain_org_rows(&visible).text;
        assert!(shown.contains(paragraph), "{shown}");

        // The same valid object under a COMMENT ancestor is wholly hidden,
        // even after multiple child headings. A peer heading ends the scope.
        let children: String = (2..=depth)
            .map(|level| format!("{} Child\n", "*".repeat(level)))
            .collect();
        let hidden =
            format!("* COMMENT grooming\n{children}{paragraph}\n* Visible\nVisible =present=.\n");
        let shown = plain_org_rows(&hidden).text;
        assert!(!shown.contains(marked), "{shown}");
        assert!(
            !plain_corpus_lines(&hidden).any(|line| line.contains(marked)),
            "hidden corpus expectation: {hidden}"
        );
        assert!(plain_corpus_lines(&hidden).any(|line| line == "Visible =present=."));
        let revealed = format!("{hidden}{paragraph}\n");
        assert!(plain_org_rows(&revealed).text.contains(paragraph));
    }

    proptest::proptest! {
        #[test]
        fn valid_verbatim_survives_only_visible_ancestry(
            body in "[a-zA-Z0-9_][a-zA-Z0-9_:]{0,32}",
            post in proptest::sample::select(vec![".", ";", " "]),
            depth in 1usize..7,
        ) {
            // Space PRE, non-whitespace borders, no delimiter in the body,
            // and a valid Org POST followed by whitespace.
            let marked = format!("={body}=");
            let paragraph = format!("Before {marked}{post} after.");
            assert_card_verbatim_visibility(&paragraph, &marked, depth);
        }
    }

    /// Every line of the repository Org files that holds emphasis, code or
    /// verbatim spans prints with its markers, in plain.
    #[test]
    fn plain_keeps_the_markers_of_every_span_in_the_repository_files() {
        let mut checked = 0;
        for_plain_org_corpus(|path, source| {
            let shown = plain_org_rows(source).text;
            let mut in_block = false;
            let mut in_drawer = false;
            for line in plain_corpus_lines(source) {
                let trimmed = line.trim_start().to_ascii_lowercase();
                if trimmed.starts_with("#+begin_") {
                    in_block = true;
                } else if trimmed.starts_with("#+end_") {
                    in_block = false;
                } else if trimmed == ":end:" {
                    in_drawer = false;
                } else if trimmed.starts_with(':')
                    && trimmed.ends_with(':')
                    && !trimmed.contains(' ')
                {
                    in_drawer = true;
                }
                if in_block
                    || in_drawer
                    || trimmed.starts_with(['#', '|', '*', ':'])
                    || ["[[", "<<", "|", "\\", "$", "^", "_{"]
                        .iter()
                        .any(|bad| line.contains(bad))
                {
                    continue;
                }
                let has_span = ['=', '~']
                    .iter()
                    .any(|marker| line.matches(*marker).count() >= 2);
                if has_span {
                    assert!(shown.contains(line.trim_end()), "{path}: {line}");
                    checked += 1;
                }
            }
        });
        assert!(checked > 100, "{checked}");
    }

    #[test]
    fn print_shows_the_default_heading_display() {
        let printed = ORG_MODE.render_preview(
            &crate::document::OutlineDocument::from_source(
                &ORG_MODE,
                "* TODO a\n** DONE b\n",
                Path::new("a.org"),
            ),
            Path::new("a.org"),
            80,
            false,
            Default::default(),
        );
        let has = |text: &str| printed.contains(&super::with_bullets(text));
        assert!(has("{1} TODO a\n"), "{printed}");
        assert!(has("*{2} DONE b\n"), "{printed}");
    }

    #[test]
    fn document_title_skips_keywords_inside_a_block_until_its_own_end() {
        let source = "#+begin_src sh\n#+end_example\n#+title: Fake\n#+end_src\n#+title: Real\n";
        assert_eq!(super::document_title(source).as_deref(), Some("Real"));
    }

    #[test]
    fn a_table_row_inside_a_block_stays_literal_until_the_blocks_own_end() {
        let source = "* T\n#+begin_src sh\n#+end_example\n| a | b |\n#+end_src\n| x | yy |\n";
        let shown = render(source, 80, false);
        assert!(shown.contains("│ | a | b |"), "{shown}");
        assert!(shown.contains("│ x │ yy │"), "{shown}");
    }

    #[test]
    fn a_hidden_line_maps_to_the_next_visible_row() {
        let source = "* A\n:PROPERTIES:\n:ID: x\n:END:\nText\n";
        let view = render_view(source, 80, false, &Folds::new(), false);
        assert_eq!(view.row_for_line(3), None);
        let row = view.first_row_at_or_after(3).unwrap();
        assert_eq!(view.row_for_line(5), Some(row));
        assert_eq!(view.first_row_at_or_after(1), view.row_for_line(1));
        assert_eq!(view.first_row_at_or_after(99), None);
    }

    #[test]
    fn javascript_org_source_block_highlights_without_regex_panic() {
        let source = "#+begin_src js\nexport const x = 1;\nfunction hello(name) { return `Hi ${name}`; }\n#+end_src\n";
        let output = render(source, 80, true);
        assert!(output.contains("hello"));
        assert!(output.contains("\x1b[38;2;"));
    }

    #[test]
    fn wrapping_inside_a_styled_span_adds_no_space_or_word() {
        let source = "* T\nalpha *bold words that keep going past the edge* beta\ngamma delta epsilon zeta eta theta\n";
        let view = render_view(source, 24, true, &Folds::new(), false);
        let plain: Vec<String> = view.text.lines().map(ov_text::strip_ansi).collect();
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
    fn reusable_tab_expansion_preserves_standalone_text_and_proof() {
        let mut scratch = String::new();
        let mut proof = Vec::new();
        for row in ["", "ordinary", "ab\tc", "\t\t", "\x1b[1m界\x1b[0m\tend"] {
            let mut standalone = Vec::new();
            let expected = super::expand_tabs_mapped::<true>(row, &mut standalone);
            let actual = super::expand_tabs_in_arena::<true>(row, &mut proof, &mut scratch);
            assert_eq!(actual, expected);
            assert_eq!(proof, standalone);
        }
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
        assert!(
            todo.contains(&super::with_bullets("{1} FIXED Done one")),
            "{todo}"
        );
        let view = render_view(
            "#+TODO: NEXT | FIXED\n* FIXED Done one\n",
            80,
            true,
            &Folds::new(),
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
        let preview = render_view(source, 80, true, &Folds::new(), true).text;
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
        let shown = render_view(source, 80, false, &Folds::new(), true).text;
        assert!(shown.contains("COMMENT private note"));
        assert!(shown.contains("Also secret"));
    }

    #[test]
    fn log_levels_have_faces_only_in_log_mode() {
        let log = ParagraphLayout::for_mode(&crate::mode::LOG_MODE);
        let org = ParagraphLayout::for_mode(&ORG_MODE);
        for level in ["ERROR", "WARN", "PERF", "INFO"] {
            assert!(!log.keyword_face(level).is_empty(), "{level}");
            assert!(org.keyword_face(level).is_empty(), "{level}");
        }
        assert_eq!(log.keyword_face("TODO"), org.keyword_face("TODO"));
        assert!(!org.keyword_face("DONE").is_empty());
    }

    #[test]
    fn document_without_explicit_title_uses_path_only_in_header() {
        let preview = render_document(
            "* COMMENT org config\n* Links\n",
            LiteralView::NONE,
            Path::new("/tmp/dentatle.org"),
            ParagraphLayout::for_mode(&ORG_MODE),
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
        let has = |text: &str| preview.contains(&super::with_bullets(text));
        assert!(has("{1} Parent\n  Parent body"));
        assert!(has("  – [ ] Parent task"));
        assert!(has("*{2} Child\n   Child body"));
        assert!(has("   │ echo child"));
        assert!(has("{1} Sibling\n  Sibling body."));
    }

    #[test]
    fn colors_headings_states_and_link_labels_like_org_faces() {
        let source = "* TODO Open\n[[file:here.org][A link]]\n** DONE Closed\nBody.\n";
        let preview = render(source, 60, true);
        // Every heading has its level's bullet, whatever its keyword.
        let level_1 = crate::tui::faces::level(1);
        let level_2 = crate::tui::faces::level(2);
        assert!(preview.contains(&format!(
            "{}{bullet}\x1b[0m{} ",
            level_1.ansi,
            level_1.ansi,
            bullet = super::heading_bullet(1, super::Decorations::default())
        )));
        assert!(preview.contains(&format!("{}TODO", crate::tui::faces::ORG_TODO.ansi)));
        assert!(preview.contains(&format!("{}A link", crate::tui::faces::LINK.ansi)));
        assert!(preview.contains(&format!(
            "{}*\x1b[0m{}{bullet}\x1b[0m{} ",
            crate::tui::faces::ORG_HIDE.ansi,
            level_2.ansi,
            crate::tui::faces::ORG_HEADLINE_DONE.ansi,
            bullet = super::heading_bullet(2, super::Decorations::default())
        )));
        assert!(preview.contains(&format!("{}DONE", crate::tui::faces::ORG_DONE.ansi)));
    }

    #[test]
    fn colors_inline_org_emphasis_and_keeps_literal_source() {
        let source = "* Styled\n=code= ~verbatim~ *bold* _under_ +strike+\n#+begin_src sh\nprintf '=literal= *literal*'\n#+end_src\n";
        let preview = render(source, 100, true);
        assert!(preview.contains("\x1b[38;2;123;194;117mcode\x1b[0m"));
        assert!(preview.contains("\x1b[38;2;255;211;155mverbatim\x1b[0m"));
        assert!(preview.contains("\x1b[1mbold\x1b[0m"));
        assert!(preview.contains("\x1b[4munder\x1b[0m"));
        assert!(preview.contains("\x1b[9mstrike\x1b[0m"));
        assert!(preview.contains("=literal= *literal*"));
    }

    #[test]
    fn cli_header_uses_title_under_comment_meta_and_path() {
        let source = "* COMMENT meta\n#+title: Visible document title\n* Body\nDetails.\n";
        let preview = render_document(
            source,
            LiteralView::NONE,
            Path::new("/tmp/example.org"),
            ParagraphLayout::for_mode(&ORG_MODE),
            76,
            false,
        );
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
        let org = ParagraphLayout::for_mode(&ORG_MODE);
        let printed = render_document("* Heading\n", LiteralView::NONE, &evil, org, 80, true);
        assert!(!printed.contains(['\x07', '\r', '\u{009b}']));
        assert!(!printed.contains("\x1b]"));
        let plain = render_document("* Heading\n", LiteralView::NONE, &evil, org, 80, false);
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
        // The label's markup shows inside the link face, markers hidden.
        assert!(preview.contains(&format!("{}Readout::decode\x1b[0m", faces::LINK)));
        faces::show_emphasis_markers();
        let preview = render(source, 80, true);
        assert!(preview.contains(&format!("{}=Readout::decode=\x1b[0m", faces::LINK)));
        faces::activate(&[]);
    }

    #[test]
    fn multiline_org_links_keep_labels_targets_and_source_rows() {
        let source = "Before [[file:../C1/index.org][C1\nreport]] after [[https://example.invalid/second][second]].\n";
        for width in [100, 54, 30] {
            for color in [false, true] {
                let folded = Folds::new();
                let input = super::RenderInput {
                    source,
                    width,
                    color,
                    folded: &folded,
                    show_drawers: false,
                    highlight_source_blocks: false,
                    layout: ParagraphLayout::for_mode(&ORG_MODE),
                    literals: LiteralView::NONE,
                    todo: None,
                };
                let mut view = super::RenderOutput::default();
                super::Renderer::default().render(&input, &mut view);
                assert_eq!(
                    view.fallback.as_ref().unwrap().what,
                    "multiline link description"
                );
                let reference = super::render_reference(&input);
                assert_eq!(view.text, reference.text);
                let plain = ov_text::strip_ansi(&view.text);
                let words = plain
                    .split_whitespace()
                    .filter(|word| *word != "↪")
                    .collect::<Vec<_>>();
                assert_eq!(words.join(" "), "Before C1 report after second.");
                assert_eq!(view.source_first_lines.first().copied().flatten(), Some(1));
                assert_eq!(view.source_lines.last().copied().flatten(), Some(2));
                if color {
                    view.index_rows();
                    let hits = view.links();
                    assert!(hits.iter().any(
                        |hit| hit.drawn.target_text(source) == "https://example.invalid/second"
                    ));
                    let mut label = String::new();
                    for hit in hits
                        .iter()
                        .filter(|hit| hit.drawn.target_text(source) == "file:../C1/index.org")
                    {
                        let shown = view.plain_row(hit.row);
                        label.extend(shown.chars().skip(hit.start).take(hit.end - hit.start));
                    }
                    assert_eq!(label.split_whitespace().collect::<String>(), "C1report");
                }
            }
        }
    }

    #[test]
    fn paragraph_edges_keep_hidden_source_whitespace() {
        let folds = Folds::new();
        for source in ["Alpha  \nBeta\n", "- alpha\n  beta\n", "- café  \n  漢字\n"] {
            for width in [8, 54] {
                let input = super::RenderInput {
                    source,
                    width,
                    color: false,
                    folded: &folds,
                    show_drawers: false,
                    highlight_source_blocks: false,
                    layout: ParagraphLayout::for_mode(&ORG_MODE),
                    literals: LiteralView::NONE,
                    todo: None,
                };
                let facts = std::sync::Arc::new(super::conversion::Facts::default());
                let mut renderer = super::PositionRenderer::default();
                renderer.set_conversion_facts(facts, 20);
                let mut actual = super::RenderOutput::default();
                renderer.render(&input, &mut actual);
                renderer.render(&input, &mut actual);
                let (_, allocations) = crate::alloc_count::count_allocations(|| {
                    for _ in 0..8 {
                        renderer.render(&input, &mut actual);
                    }
                });
                assert_eq!(allocations, 0, "warm whitespace render at width {width}");
                let expected = super::render_reference_impl::<true>(&input);
                assert_eq!(actual.text, expected.text);
                assert_eq!(actual.provenance, expected.provenance);
                for (byte, ch) in source.char_indices() {
                    if ch == ' '
                        && (source[..byte].ends_with("Alpha")
                            || source[..byte].ends_with("Alpha ")
                            || source[..byte].ends_with('\n')
                            || source[..byte].ends_with("\n "))
                    {
                        assert!(
                            actual
                                .provenance
                                .iter()
                                .any(|run| run.kind == super::provenance::Kind::Hidden
                                    && run.source.contains(&byte)),
                            "missing hidden whitespace at {byte} in {source:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn canonical_recipes_replay_joined_paragraphs_and_reordered_tables() {
        let source = "First *marked* words and [[file:target][a long label]] across\na joined source line with 漢字 and more words.\n";
        let folds = Folds::new();
        let facts = std::sync::Arc::new(super::conversion::Facts::default());
        for source in [
            source,
            "| one long cell with *markup* and links | 42 |\n| another cell 漢字 and words | 7 |\n",
        ] {
            for width in [18, 54] {
                let input = super::RenderInput {
                    source,
                    width,
                    color: true,
                    folded: &folds,
                    show_drawers: false,
                    highlight_source_blocks: false,
                    layout: ParagraphLayout::for_mode(&ORG_MODE),
                    literals: LiteralView::NONE,
                    todo: None,
                };
                let mut renderer = super::PositionRenderer::default();
                renderer.set_conversion_facts(facts.clone(), 20);
                let mut actual = super::RenderOutput::default();
                renderer.render(&input, &mut actual);
                let expected = super::render_reference_impl::<true>(&input);
                assert_eq!(actual.text, expected.text);
                assert_eq!(actual.provenance, expected.provenance);
                let mut at = 0;
                for row in actual.text.split_inclusive('\n') {
                    let mut replay = Vec::new();
                    assert!(
                        actual
                            .conversion_layout
                            .replay_window(at..at + row.len(), &mut replay),
                        "missing recipe at {at} for {row:?} in {source:?}"
                    );
                    let mut expected_row = Vec::new();
                    super::provenance::compose(
                        &mut expected_row,
                        &[super::provenance::Run {
                            kind: super::provenance::Kind::Copied,
                            rendered: at..at + row.len() - 1,
                            source: at..at + row.len() - 1,
                        }],
                        &expected.provenance,
                    );
                    assert_eq!(replay, expected_row);
                    at += row.len();
                }
                let mut before = Vec::new();
                actual
                    .conversion_layout
                    .positions_window(0..actual.text.len(), &mut before);
                actual.shift_position_layout(9);
                let mut title = Vec::new();
                assert!(!actual.conversion_layout.replay_window(0..9, &mut title));
                assert!(title.is_empty());
                let mut after = Vec::new();
                actual
                    .conversion_layout
                    .positions_window(9..9 + actual.text.len(), &mut after);
                for run in &mut before {
                    run.rendered.start += 9;
                    run.rendered.end += 9;
                }
                assert_eq!(after, before);
            }
        }
    }

    #[test]
    fn reference_all_blank_separator_and_math_rows_have_recipes() {
        // orgize rejects a center block containing only whitespace before
        // reference rendering. Keep a visible line here; fused tests exercise
        // the blank-only block and its surviving first-row authority directly.
        let fixtures = [
            "",
            "\n \t\n",
            "#+title: Hidden\n#+options: toc:nil\n",
            "* H\nBody\n \t\nNext\n",
            "* H\n#+begin_center\n\n \t\nCentered\n#+end_center\n",
            "#+begin_example\n\n \t\n\n#+end_example\n",
            "* H\n| a | b |\n|---+---|\n#+name: second\n| c | d |\n|---+---|\n",
            "* H\n:PROPERTIES:\n:ID: value\n\n:END:\nBody\n",
            "* Math\nBefore\n\\[\nx^2 + y^2\n\\]\nAfter $x^2$.\n",
        ];
        for source in fixtures {
            for width in [100, 54, 18] {
                for color in [false, true] {
                    for plain in [false, true] {
                        for drawers in [false, true] {
                            let folds = Folds::new();
                            let mut layout = ParagraphLayout::for_mode(&ORG_MODE);
                            if plain {
                                layout.decorations = super::Decorations::Plain;
                            }
                            let input = super::RenderInput {
                                source,
                                width,
                                color,
                                folded: &folds,
                                show_drawers: drawers,
                                highlight_source_blocks: false,
                                layout,
                                literals: LiteralView::NONE,
                                todo: None,
                            };
                            let actual = super::render_reference_with_policy::<true, true>(
                                &input,
                                Some((
                                    std::sync::Arc::new(super::conversion::Facts::default()),
                                    41,
                                )),
                            );
                            assert!(actual.conversion_layout.has_disjoint_rows());
                            let oracle =
                                super::render_reference_with_policy::<true, true>(&input, None);
                            assert_eq!(actual.text, oracle.text);
                            assert_eq!(actual.provenance, oracle.provenance);
                            let mut start = 0;
                            for row in actual.text.split_inclusive('\n') {
                                let end = start + row.len();
                                let mut replay = Vec::new();
                                assert!(actual.conversion_layout.replay_window(start..end, &mut replay), "source {source:?}, row {row:?}, width {width}, plain {plain}, drawers {drawers}");
                                let mut expected = Vec::new();
                                super::provenance::compose(
                                    &mut expected,
                                    &[super::provenance::Run {
                                        kind: super::provenance::Kind::Copied,
                                        rendered: start..end,
                                        source: start..end,
                                    }],
                                    &oracle.provenance[..oracle
                                        .provenance
                                        .partition_point(|run| run.rendered.start < end)],
                                );
                                expected.retain(|run| run.kind.has_source());
                                assert_eq!(replay, expected, "source {source:?}, row {row:?}");
                                start = end;
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn reference_recipes_keep_block_table_and_following_paragraph_authority() {
        let source = "* TODO Heading\n| | words with *markup* | 42 |\n| missing |\n|---+---+---|\n\n#+begin_example\n,* quoted [[file:target][label]]\n\n  tab\tand 漢字 wrap across a long long long physical line\n#+end_example\n\nFollowing *paragraph* with fresh source authority.\n";
        for plain in [false, true] {
            for color in [false, true] {
                for width in [18, 54, 100] {
                    for folded in [false, true] {
                        let mut folds = Folds::new();
                        if folded {
                            folds.set(
                                source.find("#+begin_example").unwrap(),
                                Some(crate::folds::Fold::Block),
                            );
                        }
                        let mut layout = ParagraphLayout::for_mode(&ORG_MODE);
                        if plain {
                            layout.decorations = super::Decorations::Plain;
                        }
                        let input = super::RenderInput {
                            source,
                            width,
                            color,
                            folded: &folds,
                            show_drawers: false,
                            highlight_source_blocks: true,
                            layout,
                            literals: LiteralView::NONE,
                            todo: None,
                        };
                        let actual = super::render_reference_with_policy::<true, true>(
                            &input,
                            Some((std::sync::Arc::new(super::conversion::Facts::default()), 41)),
                        );
                        let expected =
                            super::render_reference_with_policy::<true, true>(&input, None);
                        assert_eq!(actual.text, expected.text);
                        assert_eq!(actual.provenance, expected.provenance);
                        let mut at = 0;
                        for row in actual.text.split_inclusive('\n') {
                            let mut replay = Vec::new();
                            assert!(
                                actual
                                    .conversion_layout
                                    .replay_window(at..at + row.len(), &mut replay),
                                "unproved {row:?} width {width} plain {plain} folded {folded}"
                            );
                            let mut oracle = Vec::new();
                            super::provenance::compose_classified(
                                &mut oracle,
                                &[super::provenance::Run {
                                    kind: super::provenance::Kind::Copied,
                                    rendered: at..at + row.len(),
                                    source: at..at + row.len(),
                                }],
                                &expected.provenance,
                            );
                            oracle.retain(|run| {
                                run.kind.has_source() && run.rendered.start < at + row.len()
                            });
                            assert_eq!(
                                replay, oracle,
                                "row {row:?} width {width} plain {plain} folded {folded}"
                            );
                            at += row.len();
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn multiline_org_links_keep_supported_label_markup_and_plain_syntax() {
        let source = "Before [[file:render.rs][*Reference* renderer\n  with =inline_text= and 漢字]] continues.\n";
        for width in [100, 54, 30] {
            let colored = render_view_with_layout(
                source,
                width,
                true,
                &Folds::new(),
                false,
                ParagraphLayout::for_mode(&ORG_MODE),
                LiteralView::NONE,
            );
            let plain = ov_text::strip_ansi(&colored.text);
            assert!(!plain.contains("[["));
            assert!(plain.contains("Reference"));
            assert!(plain.contains("inline_text"));
            assert!(plain.contains("漢字"));
            let chars = drawer_face_chars(&colored.text);
            let link_face = drawer_style(faces::LINK);
            assert!(chars
                .iter()
                .any(|(ch, style)| *ch == '漢' && *style == Some(link_face)));
            let typed = render_view_with_layout(
                source,
                width,
                false,
                &Folds::new(),
                false,
                ParagraphLayout::for_mode(&ORG_MODE).with_decorations(super::Decorations::Plain),
                LiteralView::NONE,
            );
            assert_eq!(typed.text.trim(), source.trim());
        }
    }

    #[test]
    fn multiline_org_links_normalize_indented_joins_like_single_line_labels() {
        let multiline = "Before [[file:x][C1 \n  report  with  spacing]] after.\n";
        let single_line = "Before [[file:x][C1 report  with  spacing]] after.\n";
        for width in [100, 54, 30] {
            for color in [false, true] {
                let render = |source| {
                    render_view_with_layout(
                        source,
                        width,
                        color,
                        &Folds::new(),
                        false,
                        ParagraphLayout::for_mode(&ORG_MODE),
                        LiteralView::NONE,
                    )
                };
                let actual = render(multiline);
                let expected = render(single_line);
                assert_eq!(
                    ov_text::strip_ansi(&actual.text),
                    ov_text::strip_ansi(&expected.text)
                );
                assert_eq!(actual.drawn.len(), if color { 2 } else { 0 });
                assert!(actual
                    .drawn
                    .iter()
                    .all(|hit| hit.target_text(multiline) == "file:x"));
            }
        }
    }

    #[test]
    fn multiline_org_links_keep_single_line_math_conversion() {
        let source = "Before [[file:x][math \\(x^2\\)\nsecond]] after.\n";
        let view = render_view_with_layout(
            source,
            100,
            true,
            &Folds::new(),
            false,
            ParagraphLayout::for_mode(&ORG_MODE),
            LiteralView::NONE,
        );
        let text = ov_text::strip_ansi(&view.text);
        assert!(text.contains("math x² second"), "{text}");
        assert_eq!(view.drawn.len(), 2);
        assert!(view
            .drawn
            .iter()
            .all(|hit| hit.target_text(source) == "file:x"));
    }

    #[test]
    fn multiline_org_links_do_not_create_empty_paragraphs() {
        for source in [
            "Before [[file:x][\nlabel]] after.\n",
            "[[file:x][\nlabel]] after.\n",
            "Before [[file:x][first\nsecond]] after.\n",
        ] {
            let view = render_view_with_layout(
                source,
                100,
                false,
                &Folds::new(),
                false,
                ParagraphLayout::for_mode(&ORG_MODE),
                LiteralView::NONE,
            );
            assert!(view.fallback.is_some());
            assert_eq!(view.text.lines().count(), 1, "{}", view.text);
            assert!(!view.text.contains("[["));
            assert!(view.text.contains("after."));
            if source.starts_with("[[") {
                assert_eq!(view.source_first_lines, [Some(2)]);
            }
        }
    }

    #[test]
    fn multiline_org_links_preserve_reference_fallback_and_literal_blocks() {
        let source = "\\alpha Before [[file:x][first\nsecond]] after.\n\n#+begin_example\n[[file:x][literal\nlabel]]\n#+end_example\n";
        let view = render_view_with_layout(
            source,
            100,
            true,
            &Folds::new(),
            false,
            ParagraphLayout::for_mode(&ORG_MODE),
            LiteralView::NONE,
        );
        let text = ov_text::strip_ansi(&view.text);
        assert!(text.contains("Before first second after."));
        assert!(text.contains("[[file:x][literal"));
        assert!(text.contains("label]]"));
        assert_eq!(view.drawn.len(), 2);
        for drawn in &view.drawn {
            assert_eq!(drawn.target_text(source), "file:x");
        }
    }

    #[test]
    fn multiline_org_links_respect_parser_structural_boundaries() {
        for continuation in [
            "- continuation",
            ": fixed text",
            "#+RESULTS: label",
            "| cell |",
            "* Heading",
        ] {
            let source = format!("Before [[file:x][first\n{continuation}]] after.\n");
            let structure = super::visible_source(&source, &Folds::new(), false);
            assert!(structure.multiline_links.is_empty(), "{source}");
            let view = render_view_with_layout(
                &source,
                100,
                true,
                &Folds::new(),
                false,
                ParagraphLayout::for_mode(&ORG_MODE),
                LiteralView::NONE,
            );
            assert!(view.drawn.is_empty(), "{source}");
        }
    }

    #[test]
    fn multiline_org_list_links_keep_empty_first_fragment_and_indent() {
        let source = "- [[file:x][\n  label with words that will wrap at phone width and stay in this list]] after.\n- Next.\n";
        for width in [100, 54, 30] {
            let view = render_view_with_layout(
                source,
                width,
                false,
                &Folds::new(),
                false,
                ParagraphLayout::for_mode(&ORG_MODE),
                LiteralView::NONE,
            );
            let text = ov_text::strip_ansi(&view.text);
            assert!(!text.contains("[["));
            assert!(!text.contains("\n\n"));
            assert!(
                text.lines()
                    .next()
                    .unwrap()
                    .trim_start()
                    .starts_with("– label"),
                "{text}"
            );
            assert!(text.contains("Next."));
            assert_eq!(view.source_first_lines.first().copied().flatten(), Some(1));
        }
    }

    #[test]
    fn multiline_org_links_drop_any_projected_literal_overlap() {
        let source = "Before [[file:target][first\nsecond]] after.\n";
        for at in [
            source.find("target").unwrap(),
            source.find("second").unwrap(),
            source.find("]]").unwrap(),
        ] {
            let literals = crate::document::Literals::new(vec![crate::document::LiteralSpan {
                start: at,
                end: at + 1,
                kind: crate::document::LiteralKind::Text,
            }]);
            let view = render_view_with_layout(
                source,
                100,
                true,
                &Folds::new(),
                false,
                ParagraphLayout::for_mode(&ORG_MODE),
                literals.view(0..source.len()),
            );
            assert!(view.drawn.is_empty());
            let text = ov_text::strip_ansi(&view.text);
            assert!(text.contains("[[file:target][first"), "{text}");
            assert!(text.contains("second]]"));
        }
    }

    #[test]
    fn multiline_org_link_cursor_allocates_nothing() {
        let ranges = [(1, 20), (30, 40), (50, 90)];
        let mut links = super::MultilineLinks {
            source: "",
            ranges: &ranges,
            cursor: 0,
        };
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for offset in 0..100 {
                std::hint::black_box(links.at(offset));
            }
        });
        assert_eq!(allocations, 0);
        assert_eq!(links.cursor, ranges.len());
    }

    #[test]
    fn folding_hides_only_the_selected_outline_subtree() {
        let source = "* First\nFirst body.\n** Child\nChild body.\n* Second\nSecond body.\n";
        let folded = Folds::from([0]);
        let view = render_view(source, 76, false, &folded, false);
        let has = |text: &str| view.text.contains(&super::with_bullets(text));
        assert!(has("{1} First ⤷"));
        assert!(!view.text.contains("First body."));
        assert!(!view.text.contains("Child body."));
        assert!(has("{1} Second"));
        assert_eq!(view.headings.len(), 2);
        assert_eq!(view.headings[0].offset, 0);
        assert_eq!(view.headings[1].title, "Second");
    }

    #[test]
    fn a_folded_list_item_shows_its_first_line_with_a_mark() {
        let source = "* H\n- a\n  a text\n  - b\n    b text\n- c\n- d\n";
        let fold = |needle: &str| Folds::from([source.find(needle).unwrap()]);
        let text = render_view(source, 60, false, &fold("- a"), false).text;
        assert!(text.contains("– a ⤷"), "{text}");
        for hidden in ["a text", "b", "b text"] {
            assert!(
                !text.lines().any(|line| line.trim_start().ends_with(hidden)),
                "{hidden}:\n{text}"
            );
        }
        assert!(text.contains("– c") && text.contains("– d"), "{text}");
        // A nested item folds on its own.
        let text = render_view(source, 60, false, &fold("  - b"), false).text;
        assert!(text.contains("a text") && text.contains("– b ⤷"), "{text}");
        assert!(!text.contains("b text"), "{text}");
        // An item of one line has nothing to hide: no mark.
        let text = render_view(source, 60, false, &fold("- c"), false).text;
        assert!(!text.contains('⤷'), "{text}");
    }

    #[test]
    fn a_folded_block_or_drawer_shows_its_first_line_with_a_mark() {
        let source = "* H\n:LOGBOOK:\n- note\n:END:\n#+begin_src sh\necho hi\n#+end_src\n\
                      after\n#+begin_example\nshown\n#+end_example\n";
        let mut folds = Folds::new();
        folds.set(source.find(":LOGBOOK:").unwrap(), Some(Fold::Drawer));
        folds.set(source.find("#+begin_src").unwrap(), Some(Fold::Block));
        let text = render_view(source, 40, false, &folds, true).text;
        let lines: Vec<&str> = text.lines().collect();
        assert!(
            lines.iter().any(|line| line.ends_with(":LOGBOOK: ⤷")),
            "{text}"
        );
        // The folded block keeps its row's width, the mark included.
        let header = lines.iter().find(|line| line.contains("─ sh ")).unwrap();
        assert!(header.ends_with("╮ ⤷"), "{text}");
        assert_eq!(visible_width(header), 40, "{text}");
        for hidden in ["- note", ":END:", "echo hi"] {
            assert!(!text.contains(hidden), "{hidden}:\n{text}");
        }
        // Only the open block draws its bottom border.
        assert_eq!(text.matches('╰').count(), 1, "{text}");
        assert!(text.contains("after") && text.contains("shown"), "{text}");
        // Drawers hidden: the folded drawer goes with the rest.
        let text = render_view(source, 40, false, &folds, false).text;
        assert!(!text.contains("LOGBOOK"), "{text}");
    }

    #[test]
    fn a_body_fold_hides_only_the_text_before_the_first_child() {
        let source = "* First\nFirst body.\n** Child\nChild body.\n* Empty\n** Inner\n* Last\n";
        let mut folds = Folds::new();
        for heading in ["* First", "* Empty"] {
            folds.set(source.find(heading).unwrap(), Some(Fold::Body));
        }
        let view = render_view(source, 76, false, &folds, false);
        let has = |text: &str| view.text.contains(&super::with_bullets(text));
        assert!(has("{1} First …"), "{}", view.text);
        assert!(!view.text.contains("First body."));
        assert!(view.text.contains("Child body."));
        // A body fold over an empty body hides nothing and draws no marker.
        assert!(has("{1} Empty\n"), "{}", view.text);
        assert_eq!(view.headings.len(), 5);
    }

    #[test]
    fn contents_hides_whitespace_only_heading_bodies() {
        use crate::document::OutlineDocument;
        for (mode, path, source) in [
            (
                &ORG_MODE,
                "note.org",
                "* Parent\n\n** Org and Markdown rendering\n \t\n*** Child\nBody.\n** Last\n\n",
            ),
            (
                &MARKDOWN_MODE,
                "note.md",
                "# Parent\n\n## Org and Markdown rendering\n\n### Child\nBody.\n## Last\n\n",
            ),
        ] {
            let document = OutlineDocument::from_source(mode, source, Path::new(path));
            let source = document.as_ref();
            let headings: Vec<_> = crate::org_scan::lines(source)
                .filter_map(|line| match line.kind {
                    crate::org_scan::LineKind::Heading(heading) => {
                        Some((line.offset, heading.level))
                    }
                    _ => None,
                })
                .collect();
            let folds =
                Folds::to_depth(headings.iter().copied(), 3, crate::folds::DepthText::Hidden);
            for width in 12..=120 {
                for color in [false, true] {
                    let input = RenderInput {
                        source,
                        width,
                        color,
                        folded: &folds,
                        show_drawers: false,
                        highlight_source_blocks: false,
                        layout: ParagraphLayout::for_mode(mode),
                        literals: document.literals().view(0..document.len()),
                        todo: None,
                    };
                    let mut renderer = super::PositionRenderer::default();
                    renderer.set_conversion_facts(document.conversion_facts(), 0);
                    let mut actual = super::RenderOutput::default();
                    renderer.render(&input, &mut actual);
                    let reference = super::render_reference_with_conversions::<true>(
                        &input,
                        Some((document.conversion_facts(), 0)),
                    );
                    assert_eq!(actual.text, reference.text, "{path}, width {width}");
                    assert_eq!(actual.source_lines, reference.source_lines);
                    assert_eq!(actual.source_first_lines, reference.source_first_lines);
                    let plain = ov_text::strip_ansi(&actual.text);
                    assert!(
                        plain.lines().all(|row| !row.trim().is_empty()),
                        "{path}, width {width}: {plain:?}"
                    );
                    assert!(!plain.contains("Body."));
                    assert!(
                        !plain.contains('…'),
                        "Empty bodies have no marker: {plain:?}"
                    );
                    assert!(plain.contains('⤷'));
                    assert_eq!(actual.headings.len(), 4);
                    assert!(!actual.source_lines.contains(&Some(2)));
                    assert!(!actual.source_lines.contains(&Some(4)));
                }
            }
        }
    }

    #[test]
    fn interactive_rows_keep_source_lines_through_wrapping_and_hidden_metadata() {
        let source = "* Parent\n#+title: hidden\nA long line with enough words to wrap across several display rows.\n** Child\nBody.\n\n";
        let view = render_view(source, 24, false, &Folds::new(), false);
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
            keywords: None,
            headings: HeadingDisplay::default(),
            decorations: Default::default(),
        };
        let render = |source| {
            render_view_with_layout(
                source,
                120,
                false,
                &Folds::new(),
                false,
                layout,
                LiteralView::NONE,
            )
        };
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
        use crate::document::OutlineDocument;
        let layout = ParagraphLayout {
            fill_column: 36,
            markdown: true,
            keywords: None,
            headings: HeadingDisplay::default(),
            decorations: Default::default(),
        };
        let soft_source = OutlineDocument::from_source(
            &MARKDOWN_MODE,
            "# Note\nFirst line with words\ncontinued on the next line.\n",
            Path::new("note.md"),
        );
        let soft = render_view_with_layout(
            &soft_source,
            100,
            false,
            &Folds::new(),
            false,
            layout,
            soft_source.literals().view(0..soft_source.len()),
        );
        assert!(soft.text.contains("First line with words continued"));
        let hard_source = OutlineDocument::from_source(
            &MARKDOWN_MODE,
            "# Note\nFirst line with words  \ncontinued on the next line.\n",
            Path::new("note.md"),
        );
        let hard = render_view_with_layout(
            &hard_source,
            100,
            false,
            &Folds::new(),
            false,
            layout,
            hard_source.literals().view(0..hard_source.len()),
        );
        assert!(hard.text.contains("First line with words\n"));
        assert!(hard.text.contains("continued on the next line."));
    }

    #[test]
    fn markdown_list_items_reflow_across_source_line_breaks() {
        use crate::document::OutlineDocument;
        let layout = ParagraphLayout {
            fill_column: 48,
            markdown: true,
            keywords: None,
            headings: HeadingDisplay::default(),
            decorations: Default::default(),
        };
        let broken = "# Note\n- QEC: complete flattened memory DEM, 120 detectors, 1953 error\n  instructions, 502 native matching edges. Noise 0.001 at four circuit\nsites recorded by the module spike.\n- Recovery: actual counted repair contract.\n";
        let joined = "# Note\n- QEC: complete flattened memory DEM, 120 detectors, 1953 error instructions, 502 native matching edges. Noise 0.001 at four circuit sites recorded by the module spike.\n- Recovery: actual counted repair contract.\n";
        let render = |text| {
            let document = OutlineDocument::from_source(&MARKDOWN_MODE, text, Path::new("note.md"));
            render_view_with_layout(
                &document,
                100,
                false,
                &Folds::new(),
                false,
                layout,
                document.literals().view(0..document.len()),
            )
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

    fn render_org_at(source: &str, fill_column: usize) -> super::RenderOutput {
        let layout = ParagraphLayout {
            fill_column,
            markdown: false,
            keywords: None,
            headings: HeadingDisplay::default(),
            decorations: Default::default(),
        };
        render_view_with_layout(
            source,
            100,
            false,
            &Folds::new(),
            false,
            layout,
            LiteralView::NONE,
        )
    }

    fn row_text(view: &super::RenderOutput, line: usize) -> &str {
        let row = view.row_for_line(line).expect("source line has a row");
        view.text.lines().nth(row).unwrap()
    }

    #[test]
    fn org_list_items_reflow_across_source_line_breaks() {
        let broken = "* H\n- aaaa bbbb cccc dddd eeee ffff gggg hhhh iiii jjjj kkkk llll mmmm nnnn oooo pppp\n  qqqq rrrr ssss.\n  + nested item that is long enough to wrap past the fill\n    column and continues.\n1. first ordered item that\n   goes on.\n2) second ordered item that\n   goes on.\n";
        let joined = "* H\n- aaaa bbbb cccc dddd eeee ffff gggg hhhh iiii jjjj kkkk llll mmmm nnnn oooo pppp qqqq rrrr ssss.\n  + nested item that is long enough to wrap past the fill column and continues.\n1. first ordered item that goes on.\n2) second ordered item that goes on.\n";
        let broken_view = render_org_at(broken, 58);
        let joined_view = render_org_at(joined, 58);
        assert_eq!(broken_view.text, joined_view.text);
        assert!(broken_view.text.contains("oooo pppp qqqq"));
        assert!(broken_view
            .text
            .lines()
            .all(|line| super::visible_width(line) <= 58));
        // Wrapped rows hang under the item text.
        assert!(broken_view.text.contains("\n   "));
        // Every source line still maps to the row that shows its words.
        assert!(row_text(&broken_view, 3).contains("qqqq"));
        assert!(row_text(&broken_view, 5).contains("column"));
        assert!(row_text(&broken_view, 7).contains("goes on."));
        assert!(row_text(&broken_view, 9).contains("goes on."));
        assert_eq!(broken_view.row_for_line(6), broken_view.row_for_line(7));
    }

    #[test]
    fn org_list_item_kinds_join_their_continuation_lines() {
        let view = render_org_at(
            "* H\n- [ ] a checkbox\n  item\n- term :: a description\n  item\n+ plus\n  item\n  * star\n    item\n",
            80,
        );
        assert!(view.text.contains("– [ ] a checkbox item\n"));
        assert!(view.text.contains("– term :: a description item\n"));
        assert!(view.text.contains("➤ plus item\n"));
        assert!(view.text.contains("• star item\n"));
    }

    #[test]
    fn org_list_items_end_where_org_ends_them() {
        let view = render_org_at(
            "* H\n- item one\n text indented less than the item\n- item two\nplain paragraph\n1. ordered\n  short indent\n- item three\n* Heading\n  indented body\n",
            80,
        );
        let lines: Vec<&str> = view.text.lines().collect();
        assert!(lines.contains(&"  – item one"));
        assert!(lines.contains(&"  – item two"));
        assert!(lines.contains(&"  plain paragraph"));
        assert!(lines.contains(&"  1. ordered"));
        assert!(lines.contains(&"  – item three"));
        // A `*` at column 0 is a heading, not a bullet.
        assert!(lines.iter().any(|line| line.contains("Heading")));
        assert!(!view.text.contains("three Heading"));
        assert!(!view.text.contains("three indented"));
        assert!(!view.text.contains("ordered short"));
    }

    #[test]
    fn org_list_items_keep_breaks_blocks_and_keyword_lines() {
        let view = render_org_at(
            "* H\n- first part\\\\\n  second part\n  third part\n- fixed\n  : width line\n- named\n  #+name: example\n- block\n  #+begin_src sh\n  echo hi\n  #+end_src\n  after block\n- rule\n  -----\n",
            80,
        );
        let lines: Vec<&str> = view.text.lines().collect();
        assert!(lines.contains(&"  – first part"));
        assert!(lines.contains(&"    second part third part"));
        assert!(row_text(&view, 3).contains("second part"));
        assert!(row_text(&view, 4).contains("third part"));
        assert!(lines.contains(&"  – fixed"));
        assert!(lines.contains(&"  – named"));
        assert!(lines.contains(&"  – block"));
        assert!(lines.contains(&"  – rule"));
        assert!(view.text.contains("echo hi"));
        assert!(!view.text.contains("fixed :"));
        assert!(!view.text.contains("named #+name"));
        assert!(!view.text.contains("rule -----"));
    }

    #[test]
    fn words_split_like_whitespace_except_no_break_spaces_and_measure_as_visible_width() {
        let reference = |text: &str| -> Vec<String> {
            text.split(|ch: char| {
                ch.is_whitespace() && !matches!(ch, '\u{a0}' | '\u{2007}' | '\u{202f}')
            })
            .filter(|word| !word.is_empty())
            .map(str::to_owned)
            .collect()
        };
        let alphabet = [
            "a",
            " ",
            "\t",
            "\n",
            "\r",
            "\u{b}",
            "\u{c}",
            "\u{1c}",
            "\u{85}",
            "\u{a0}",
            "\u{2007}",
            "\u{202f}",
            "\u{2003}",
            "\u{3000}",
            "é",
            "界",
            "\x1b[1m",
            "👍",
            // Joiners, marks, selectors and keycaps, which join a glyph.
            "\u{200d}",
            "\u{301}",
            "\u{fe0f}",
            "\u{fe0e}",
            "\u{1f3fd}",
            "1",
            "\u{20e3}",
            "\x1b",
        ];
        let mut state = 51_u32;
        for _ in 0..20000 {
            let mut text = String::new();
            for _ in 0..(state % 12) {
                state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                text.push_str(alphabet[(state >> 16) as usize % alphabet.len()]);
            }
            state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            let mut scan = super::words(&text);
            let ours: Vec<super::Word<'_>> = scan.by_ref().collect();
            let texts: Vec<String> = ours.iter().map(|word| word.text.to_owned()).collect();
            assert_eq!(texts, reference(&text), "{text:?}");
            for word in &ours {
                assert_eq!(&text[word.start..word.start + word.text.len()], word.text);
                assert_eq!(word.width, super::visible_width(word.text), "{text:?}");
                assert_eq!(word.styled, word.text.contains('\x1b'), "{text:?}");
            }
            // The one pass measures the whole line as `visible_width` does.
            assert_eq!(scan.columns, super::visible_width(&text), "{text:?}");
        }
        for (text, expected) in [
            (
                "a[not a date] <2026-09-xx Tue>",
                vec!["a[not", "a", "date]", "<2026-09-xx", "Tue>"],
            ),
            (
                "[[2026-09-29 Tue]]<2026-09-30 Wed>.",
                vec!["[", "[2026-09-29 Tue]]", "<2026-09-30 Wed>."],
            ),
            (
                "\x1b[1m[2026-09-29 Tue]\x1b[0mλ<2026-09-30 Wed>",
                vec!["\x1b[1m[2026-09-29 Tue]\x1b[0mλ", "<2026-09-30 Wed>"],
            ),
            (
                "λ\u{a0}word\u{2003}<2026-09-29 火> tail",
                vec!["λ\u{a0}word", "<2026-09-29 火>", "tail"],
            ),
        ] {
            let mut scan = super::words(text);
            let mut end = 0;
            for expected in expected {
                let word = scan.next().unwrap();
                let start = end + text[end..].find(expected).unwrap();
                assert_eq!(word.separator_start, end);
                assert_eq!(word.start, start);
                assert_eq!(word.text, expected);
                assert_eq!(word.width, super::visible_width(expected));
                assert_eq!(word.styled, expected.contains('\x1b'));
                end = start + expected.len();
            }
            assert!(scan.next().is_none());
            assert_eq!(scan.columns, super::visible_width(text));
        }
    }

    #[test]
    fn timestamp_words_keep_calendar_forms_whole() {
        let dates = [
            "[2026-09-29 Tue]",
            "<2026-09-29 Tue>",
            "[2026-09-29 Tue 13:00]",
            "<2026-09-29 13:00-14:00>",
            "[2026-09-29 Tue +1w]",
            "<2026-09-29 Tue ++2w --3d>",
            "[2026-09-29 Tue .+1m -2d]",
            "[2026-09-29 Tue]--[2026-09-30 Wed]",
            "<2026-09-29 13:00>--<2026-09-30 14:00>",
            "<2026-09-29 火 13:00>",
        ];
        for date in dates {
            for width in [100, 54] {
                let prefix = "x ".repeat(width / 2 - 4);
                for (before, after) in [("", ""), ("\x1b[1m", "\x1b[0m")] {
                    let text = format!("{prefix}{before}{date}{after} tail");
                    let mut rows = super::WrapRows::default();
                    let mut out = String::new();
                    rows.wrap_into::<false>(
                        &mut out,
                        &text,
                        width,
                        false,
                        super::Hang::Marker,
                        true,
                    );
                    let plain = ov_text::strip_ansi(&out);
                    assert!(
                        plain.lines().any(|row| row.contains(date)),
                        "{width}: {plain}"
                    );
                    assert!(plain.lines().all(|row| super::visible_width(row) <= width));
                    let words: Vec<_> = super::words(&text).collect();
                    assert!(words
                        .iter()
                        .any(|word| ov_text::strip_ansi(word.text).contains(date)));
                    for word in words {
                        assert_eq!(word.width, super::visible_width(word.text));
                    }
                }
            }
        }
        let malformed = "[2026-09-xx Tue] <2026-09-29 Tue +x> [ordinary bracket text]";
        assert_eq!(
            super::words(malformed)
                .map(|word| word.text)
                .collect::<Vec<_>>(),
            malformed.split_whitespace().collect::<Vec<_>>()
        );
    }

    #[test]
    fn attached_timestamp_boundaries_do_not_insert_spaces_or_split_a_fitting_date() {
        let date = "[2026-09-29 Tue 13:00]";
        for width in [100, 54] {
            for prefix in ["x".repeat(width - 6), "λ".repeat(width - 6)] {
                let text = format!("{prefix}{date}{date}.");
                let mut rows = super::WrapRows::default();
                let mut out = String::new();
                rows.wrap_into::<false>(&mut out, &text, width, false, super::Hang::Marker, true);
                assert_eq!(out.replace('\n', ""), text);
                assert_eq!(out.matches(date).count(), 2, "{out}");
                assert!(
                    out.lines().all(|row| super::visible_width(row) <= width),
                    "{out}"
                );
            }
        }
    }

    #[test]
    fn timestamp_wraps_keep_source_lines_and_link_ownership() {
        let date = "[2026-09-29 Tue 13:00 +1w]";
        for width in [100, 54] {
            for color in [false, true] {
                for enclosure in [
                    date.to_owned(),
                    format!("*{date}*"),
                    format!("[[https://example.invalid/date][{date}]]"),
                ] {
                    let source = format!(
                        "{}\n{enclosure}\nfollowing words\n",
                        "x ".repeat(width / 2 - 4)
                    );
                    let folds = Folds::new();
                    let input = super::RenderInput {
                        source: &source,
                        width,
                        color,
                        folded: &folds,
                        show_drawers: false,
                        highlight_source_blocks: false,
                        layout: ParagraphLayout::for_mode(&ORG_MODE).with_fill_column(width),
                        literals: LiteralView::NONE,
                        todo: None,
                    };
                    let mut view = super::RenderOutput::default();
                    super::Renderer::default().render(&input, &mut view);
                    let reference = super::render_reference(&input);
                    assert_eq!(view.text, reference.text);
                    assert_eq!(view.source_lines, reference.source_lines);
                    let plain = ov_text::strip_ansi(&view.text);
                    let row = plain
                        .lines()
                        .position(|row| row.contains(date))
                        .unwrap_or_else(|| panic!("{plain}"));
                    assert_eq!(view.source_first_lines[row], Some(2), "{plain}");
                    assert_eq!(view.source_lines[row], Some(3), "{plain}");
                    if color && enclosure.starts_with("[[") {
                        view.index_rows();
                        assert!(view
                            .links_on(row)
                            .iter()
                            .any(|hit| hit.drawn.target_text(&source)
                                == "https://example.invalid/date"));
                    }
                }
            }
        }
    }

    #[test]
    fn oversized_timestamps_wrap_without_overflow_or_character_loss() {
        let date = "[2026-09-29 Tue 13:00 ++1w --2d]--[2026-09-30 Wed 14:00 +1m]";
        for width in [100, 54, 14] {
            let mut rows = super::WrapRows::default();
            let mut out = String::new();
            rows.wrap_into::<false>(&mut out, date, width, false, super::Hang::Marker, true);
            assert_eq!(out.replace('\n', ""), date);
            assert!(
                out.lines().all(|row| super::visible_width(row) <= width),
                "{out}"
            );
            assert!(rows.words.iter().all(|bounds| bounds.unwrap().0 == 0));
        }
    }

    #[test]
    fn timestamp_tabs_measure_at_the_destination_and_warm_wrapping_allocates_nothing() {
        let date = "<2026-09-29\t火\t13:00\t+1w>";
        for width in [100, 54, 14] {
            let text = format!("{}\x1b[1m{date}\x1b[0m tail", "x ".repeat(width / 2 - 4));
            let mut scan = super::words(&text);
            while scan.next().is_some() {}
            assert_eq!(scan.columns, super::visible_width(&text));
            let mut rows = super::WrapArena::<true>::default();
            let mut out = String::new();
            rows.wrap_into::<false>(&mut out, &text, width, false, super::Hang::Marker, true);
            assert!(
                out.lines().all(|row| super::visible_width(row) <= width),
                "{out}"
            );
            let expected = out.clone();
            let ((), allocations) = crate::alloc_count::count_allocations(|| {
                for _ in 0..20 {
                    out.clear();
                    rows.wrap_into::<false>(
                        &mut out,
                        &text,
                        width,
                        false,
                        super::Hang::Marker,
                        true,
                    );
                }
            });
            assert_eq!(out, expected);
            assert_eq!(allocations, 0);
        }
    }

    #[test]
    fn rewrapping_into_a_warm_arena_does_not_allocate() {
        let line = format!(
            "  1. {}",
            "\x1b[38;2;1;2;3mcode\x1b[0m words and a /long/path/that/breaks/at/the/edge "
                .repeat(40)
        );
        for text in [
            line.as_str(),
            "[ordinary bracket text] <2026-09-xx Tue>",
            "\x1b[1m[2026-09-29 Tue]\x1b[0m<2026-09-30\t火\t13:00>",
        ] {
            let ((), allocations) = crate::alloc_count::count_allocations(|| {
                for _ in 0..20 {
                    let mut scan = super::words(std::hint::black_box(text));
                    for word in scan.by_ref() {
                        std::hint::black_box(word);
                    }
                    std::hint::black_box(scan.columns);
                }
            });
            assert_eq!(allocations, 0);
        }
        let mut rows = super::WrapRows::default();
        let mut out = String::new();
        rows.wrap_into::<false>(&mut out, &line, 30, false, super::Hang::Marker, true);
        let wrapped = out.clone();
        let ((), allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..10 {
                out.clear();
                rows.wrap_into::<false>(&mut out, &line, 30, false, super::Hang::Marker, true);
            }
        });
        assert_eq!(out, wrapped);
        assert!(rows.ranges.len() > 40);
        assert_eq!(allocations, 0);
    }

    #[test]
    fn numbered_continuations_keep_the_preceding_word_and_source_bounds() {
        let line = "This is the 界 1. item tail";
        let mut rows = super::WrapRows::default();
        let mut out = String::new();
        rows.wrap_into::<true>(&mut out, line, 16, false, super::Hang::Marker, true);

        assert_eq!(out, "This is the\n界 1. item tail\n");
        assert_eq!(rows.words, [Some((0, 8)), Some((12, 24))]);

        let too_narrow = "This is the 界 1. item tail";
        out.clear();
        rows.wrap_into::<true>(&mut out, too_narrow, 11, false, super::Hang::Marker, true);
        assert_eq!(out, "This is the\n界 1. item\ntail\n");
        assert!(out.lines().all(|row| super::visible_width(row) <= 11));
        assert!(out.lines().all(|row| !row.is_empty()));

        out.clear();
        rows.wrap_into::<true>(
            &mut out,
            "alpha previous 1. following",
            22,
            false,
            super::Hang::Marker,
            true,
        );
        assert_eq!(out, "alpha previous 1.\nfollowing\n");

        let overlong_following = "alpha previous 1. extraordinarilylong";
        out.clear();
        rows.wrap_into::<true>(
            &mut out,
            overlong_following,
            16,
            false,
            super::Hang::Marker,
            true,
        );
        assert!(out.contains("previous 1.\n"), "{out:?}");
        assert!(out.lines().all(|row| super::visible_width(row) <= 16));
        let source_without_spaces: String = overlong_following
            .chars()
            .filter(|ch| !ch.is_whitespace())
            .collect();
        let output_without_spaces: String = out.chars().filter(|ch| !ch.is_whitespace()).collect();
        assert_eq!(output_without_spaces, source_without_spaces);

        let first_row_marker = "1. item remains a first-row marker";
        out.clear();
        rows.wrap_into::<true>(
            &mut out,
            first_row_marker,
            12,
            false,
            super::Hang::Marker,
            true,
        );
        assert!(out.starts_with("1. item\n"), "{out:?}");
    }

    #[test]
    fn a_long_line_whose_escapes_hide_its_fit_stays_whole() {
        // Longer than the row in bytes, not in columns: one row, as typed.
        let line = "\x1b[1mbold\x1b[0m  and   \x1b[3mspaced\x1b[0m";
        assert!(line.len() > 20);
        assert_eq!(super::wrap_line(line, 20, false), vec![line.to_owned()]);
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
        let view = render_view(source, 40, true, &Folds::new(), false);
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
        let wide = render_view(&source, 160, false, &Folds::new(), false);
        assert_eq!(
            wide.source_lines
                .iter()
                .filter(|line| **line == Some(3))
                .count(),
            1
        );
        assert!(!wide.text.contains('↪'));
        assert!(wide.text.lines().all(|line| visible_width(line) <= 160));

        let narrow = render_view(&source, 50, false, &Folds::new(), false);
        assert!(
            narrow
                .source_lines
                .iter()
                .filter(|line| **line == Some(3))
                .count()
                > 1
        );
        assert!(narrow.text.contains("│ ↪ "));
        assert!(narrow.text.lines().all(|line| visible_width(line) <= 50));

        // The sigil is drawn in the line-wrap-continuation face.
        let colored = render_view(&source, 50, true, &Folds::new(), false);
        assert!(colored
            .text
            .contains(&format!("{}↪", faces::LINE_WRAP_CONTINUATION.ansi)));
    }

    #[test]
    fn results_other_blocks_and_timestamps_keep_org_faces_and_source_rows() {
        let source = "* Example\n<2026-09-25 Fri> [2026-09-25 Fri]\n#+RESULTS:\n: value\n#+begin_example\n| literal | table |\n#+end_example\n#+begin_quote\nquoted text\n#+end_quote\n#+begin_export html\n<b>html</b>\n#+end_export\n";
        let view = render_view(source, 80, true, &Folds::new(), false);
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
        let view = render_view(source, 80, true, &Folds::new(), false);
        assert!(view.text.contains("\x1b[38;2;188;143;203mx²+y²=z²"));
        assert!(view.text.contains("\x1b[38;2;188;143;203ma+b"));
        assert!(view.text.contains("\x1b[38;2;188;143;203m  ╭─ align"));
        assert_eq!(view.source_lines.len(), view.text.lines().count());
        assert!(view.source_lines.contains(&Some(4)));
    }

    #[test]
    fn dollar_math_renders_even_when_org_parser_only_finds_nested_commands() {
        let source = "* Math\n$x\\in\\mathbb{R}$ and ~ $literal$ ~\n";
        let view = render_view(source, 80, false, &Folds::new(), false);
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
        let markdown =
            MARKDOWN_MODE.prepare("| Name | Value |\n| :--- | ---: |\n| a | 1 |\n", None);
        let plain = render_view_with_layout(
            &markdown,
            80,
            false,
            &Folds::new(),
            false,
            ParagraphLayout {
                fill_column: 80,
                markdown: true,
                keywords: None,
                headings: HeadingDisplay::default(),
                decorations: Default::default(),
            },
            markdown.literal_view(),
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
        let view = render_view(source, 54, true, &Folds::new(), false);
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
            let view = render_view(&source, 80, true, &Folds::new(), false);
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
        let view = render_view(source, 160, true, &Folds::new(), false);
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
        let view = render_view(source, 90, true, &Folds::new(), false);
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
        assert_eq!(super::code::syntax_extension("emamux"), "py");
        assert_eq!(super::code::syntax_extension("emamux-py"), "py");
        assert_eq!(super::code::syntax_extension("emamux-sh"), "sh");
        assert_eq!(super::code::syntax_extension("emamux-sql"), "sql");
    }

    #[test]
    fn bracketed_pandoc_link_labels_keep_the_final_bracket() {
        let source = "* Proof\nSee [[#eq:sample][[eq:sample]]].\n";
        let view = render_view(source, 80, false, &Folds::new(), false);
        assert!(view.text.contains("[eq:sample]"));
        assert!(!view.text.contains("(<#eq:sample>)"));
        assert!(!view.text.contains("[[#eq:sample]"));
    }

    #[test]
    fn undescribed_custom_id_links_use_the_heading_title() {
        let source = "* Numerical obstruction\n:PROPERTIES:\n:CUSTOM_ID: part:numerical\n:END:\nSee [[#part:numerical][]].\n";
        let view = render_view(source, 90, true, &Folds::new(), false);
        assert!(view
            .text
            .contains("\x1b[1;4;38;2;81;175;239mNumerical obstruction"));
        assert!(!view.text.contains("#part:numerical"));
    }

    #[test]
    fn custom_id_labels_follow_validated_property_owners() {
        let source = "* Real\n:PROPERTIES:\n:CUSTOM_ID: shared\n:END:\n* Text impostor\n:CUSTOM_ID: shared\n* Fake\n#+begin_src org\n:CUSTOM_ID: shared\n#+end_src\nPlain :CUSTOM_ID: shared text.\nSee [[#shared]].\n";
        let view = render_view(source, 90, false, &Folds::new(), false);
        let shown = ov_text::strip_ansi(&view.text);
        assert!(shown.contains("See Real."), "{shown}");
        assert!(!shown.contains("See Fake."), "{shown}");
        let followed = crate::target_selection::internal_link(
            source,
            std::path::Path::new("test.org"),
            "#shared",
        )
        .unwrap()
        .unwrap();
        assert!(matches!(
            followed,
            crate::target_selection::InternalLink::Here(
                crate::navigation_target::InitialTarget::Jump(
                    crate::navigation_target::JumpTarget::Line(1)
                )
            )
        ));
    }

    #[test]
    fn duplicate_custom_id_labels_match_ambiguous_link_resolution() {
        let source = "* First\n:PROPERTIES:\n:CUSTOM_ID: duplicate\n:END:\n* Second\n:PROPERTIES:\n:CUSTOM_ID: duplicate\n:END:\nSee [[#duplicate]].\n";
        let view = render_view(source, 90, false, &Folds::new(), false);
        let shown = ov_text::strip_ansi(&view.text);
        assert!(!shown.contains("See First."), "{shown}");
        assert!(!shown.contains("See Second."), "{shown}");
        assert!(shown.contains("duplicate"), "{shown}");
        let error = match crate::target_selection::internal_link(
            source,
            std::path::Path::new("test.org"),
            "#duplicate",
        ) {
            Err(error) => error,
            Ok(_) => panic!("duplicate custom ID unexpectedly resolved"),
        };
        assert!(error.to_string().contains("more than once"));
    }

    #[test]
    fn named_targets_and_equation_labels_are_hidden_in_pretty_view() {
        let source = "* Proof\n<<eq:sample>>\nThe equation \\[x=1.\\label{eq:other}\\] follows.\n";
        let view = render_view(source, 90, false, &Folds::new(), false);
        assert!(!view.text.contains("<<eq:sample>>"));
        assert!(!view.text.contains("<<eq:other>>"));
        assert!(!view.text.contains("\\label"));
        assert!(view.text.contains("The equation"));
    }

    #[test]
    fn multiline_display_math_renders_whole_on_its_own_row() {
        let source = "* Math\nHere \\[\\mathcal{U}(A)=\\mathcal D_{\\mathrm{proj}}(C),\n \\qquad \\mathbb{P}^1\\subseteq C.\\] Done.\n";
        let view = render_view(source, 90, true, &Folds::new(), false);
        assert!(!view.text.contains("\\["));
        assert!(!view.text.contains("\\]"));
        assert!(view.text.contains("𝒰"));
        assert!(view.text.contains("ℙ¹"));
        assert!(view.text.contains("Done."));
    }

    #[test]
    fn wide_table_wraps_cells_with_a_continuation_sigil_and_keeps_source_lines() {
        let source = "* Risk\n| Risk | Disposition |\n|------+-------------|\n| Browser smoke accepts an old package merely because its JS file exists | Require fresh smoke on each platform. |\n";
        let view = render_view(source, 60, false, &Folds::new(), false);
        let table_rows: Vec<_> = view
            .text
            .lines()
            .filter(|line| line.contains('│'))
            .collect();
        assert!(table_rows.len() > 3);
        assert!(table_rows.iter().any(|line| line.contains("↪ │")));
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
    fn narrow_table_shares_width_by_content_not_equally() {
        // A column of short keys beside a long description at 30 columns:
        // the keys keep their words whole and the description gets the rest.
        let source = "* Keys\n| Keys | Command |\n|------+---------|\n| C-x b | pick another buffer by its name |\n| M-x | run any named command |\n";
        let view = render_view(source, 30, false, &Folds::new(), false);
        let rows: Vec<String> = view
            .text
            .lines()
            .filter(|line| line.contains('│'))
            .map(ov_text::strip_ansi)
            .collect();
        assert!(rows.iter().all(|line| visible_width(line) <= 30));
        let cells: Vec<Vec<&str>> = rows
            .iter()
            .map(|row| row.split('│').map(str::trim).collect())
            .collect();
        // No key wraps, so the keys column holds "C-x b" on one row.
        assert!(cells.iter().any(|row| row.contains(&"C-x b")));
        // The second column is wider than the first (it holds the long text).
        let first = rows[0].split('│').nth(1).unwrap().chars().count();
        let second = rows[0].split('│').nth(2).unwrap().chars().count();
        assert!(second > first, "{rows:#?}");
    }

    fn assert_table_clipped(output: &str) {
        let plain = ov_text::strip_ansi(output);
        let rows: Vec<_> = plain.lines().collect();
        assert_eq!(rows.len(), 2, "{plain:?}");
        assert!(rows[0].contains('a'), "{plain:?}");
        assert!(rows.iter().all(|row| visible_width(row) <= 10), "{plain:?}");
        assert!(!plain.contains('↪'), "{plain:?}");
    }

    #[test]
    fn org_table_below_structural_floor_clips_without_hidden_continuations() {
        let source = "| a | long header |\n|---+-------------|\n";
        let output = render_view(source, 10, false, &Folds::new(), false);
        assert_table_clipped(&output.text);
    }

    #[test]
    fn markdown_table_below_structural_floor_clips_without_hidden_continuations() {
        let source = "| a | long header |\n|---|-------------|\n";
        assert_table_clipped(&markdown_view(source, 10));
    }

    #[test]
    fn plain_narrow_table_clips_but_a_fitting_table_stays_whole() {
        let source = "| alpha | beta | gamma |\n|-------+------+-------|\n";
        let render_at = |width| {
            render_view_with_layout(
                source,
                width,
                false,
                &Folds::new(),
                false,
                ParagraphLayout::for_tree(Decorations::Plain),
                LiteralView::NONE,
            )
            .text
        };
        let clipped = render_at(12);
        assert_eq!(clipped.lines().count(), 2, "{clipped:?}");
        assert!(clipped.lines().all(|line| visible_width(line) <= 12));
        let fitting = render_at(13);
        assert!(fitting.contains("gamma"), "{fitting:?}");
    }

    #[test]
    fn clipped_table_never_admits_hidden_links() {
        let source =
            "| [[https://example.org/visible][a]] | x | [[https://example.org/hidden][hidden]] |\n";
        let mut output = render_view(source, 10, true, &Folds::new(), false);
        output.index_rows();
        let targets: Vec<_> = output
            .links()
            .iter()
            .map(|link| output.drawn_target_str(link.drawn, source).unwrap())
            .collect();
        assert_eq!(
            targets,
            ["https://example.org/visible"],
            "{:?}",
            output.text
        );
    }

    #[test]
    fn clipped_table_keeps_only_visible_source_authority() {
        use super::{PositionRenderer, RenderOutput};
        let source = "| a | x | hidden |\n";
        let folds = Folds::new();
        let request = RenderInput {
            source,
            width: 10,
            color: false,
            folded: &folds,
            show_drawers: false,
            highlight_source_blocks: false,
            layout: ParagraphLayout::for_tree(Decorations::Terminal),
            literals: LiteralView::NONE,
            todo: None,
        };
        let mut output = RenderOutput::default();
        PositionRenderer::default().render(&request, &mut output);
        let visible = source.find('a').unwrap();
        let hidden = source.find("hidden").unwrap();
        assert!(output.provenance.iter().any(|run| run.kind.has_source()
            && run.source.start <= visible
            && visible < run.source.end));
        assert!(!output.provenance.iter().any(|run| run.kind.has_source()
            && run.source.start <= hidden
            && hidden < run.source.end));
    }

    #[test]
    fn fit_table_widths_shrinks_toward_content_in_proportion() {
        use super::table::fit_table_widths;
        // Fits: unchanged.
        let mut widths = [5, 10];
        fit_table_widths(&mut widths, &[2, 4], 40);
        assert_eq!(widths, [5, 10]);
        // Shrinks: every column stays between its minimum and natural width,
        // and the columns fill the budget.
        let mut widths = [12, 40];
        fit_table_widths(&mut widths, &[3, 8], 30);
        assert_eq!(widths.iter().sum::<usize>(), 30 - 7);
        assert!(widths[0] >= 3 && widths[0] <= 12);
        assert!(widths[1] >= 8 && widths[1] <= 40);
        assert!(widths[1] > widths[0]);
        // Minimums alone do not fit: one shared cap.
        let mut widths = [20, 20, 20];
        fit_table_widths(&mut widths, &[10, 10, 10], 25);
        assert_eq!(widths, [5, 5, 5]);
        // A short column never exceeds its longest cell.
        let mut widths = [6, 100];
        fit_table_widths(&mut widths, &[6, 10], 60);
        assert_eq!(widths, [6, 47]);
    }

    #[test]
    fn wrapped_table_preserves_inline_emphasis_on_continuation_rows() {
        let source = "* Notes\n| First | Second |\n|-------+--------|\n| A very long *bold phrase across a wrapped cell* | =code= stays styled |\n";
        let view = render_view(source, 42, true, &Folds::new(), false);
        assert!(view.text.contains("\x1b[1m"));
        assert!(view.text.contains("\x1b[38;2;123;194;117mcode"));
        assert!(view.text.lines().any(|line| line.contains("↪")));
        assert!(view
            .text
            .contains(&format!("{}↪", faces::LINE_WRAP_CONTINUATION.ansi)));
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
        let normal = render_view(source, 80, false, &Folds::new(), false).text;
        let shown = render_view(source, 80, false, &Folds::new(), true).text;
        assert!(!normal.contains("visible-on-demand"));
        assert!(shown.contains("visible-on-demand"));
        assert!(!normal.contains("hidden"));
        assert!(shown.contains("hidden"));
    }
    #[test]
    fn visible_heading_keywords_have_exact_copied_source_bytes() {
        use super::provenance::Kind;
        use super::{PositionRenderer, RenderOutput};
        use crate::document::OutlineDocument;
        let source = "#+TODO: NEXT | FINISHED\n* TODO Task\n** NEXT Other\n* FINISHED Complete\n";
        let path = Path::new("keywords.org");
        let document = OutlineDocument::from_source(crate::mode::mode_for(path), source, path);
        for markers in [
            super::KeywordMarkers::Off,
            super::KeywordMarkers::Complement,
            super::KeywordMarkers::Replace,
        ] {
            for color in [false, true] {
                let mut layout = ParagraphLayout::for_mode(crate::mode::mode_for(path));
                layout.headings.keyword_markers = markers;
                let folds = Folds::new();
                let input = RenderInput {
                    source,
                    width: 24,
                    color,
                    folded: &folds,
                    show_drawers: false,
                    highlight_source_blocks: false,
                    layout,
                    literals: document.literals().view(0..source.len()),
                    todo: None,
                };
                let mut renderer = PositionRenderer::default();
                renderer.set_conversion_facts(document.conversion_facts(), 0);
                let mut fused = RenderOutput::default();
                renderer.render(&input, &mut fused);
                fused.index_rows();
                fused.bind_positions(&document, 0);
                let mut reference = super::render_reference_with_conversions::<true>(
                    &input,
                    Some((document.conversion_facts(), 0)),
                );
                reference.index_rows();
                reference.bind_positions(&document, 0);
                for output in [&fused, &reference] {
                    for stars in ["* TODO", "** NEXT", "* FINISHED"] {
                        let start = source.find(stars).unwrap();
                        let length = stars.bytes().take_while(|byte| *byte == b'*').count();
                        assert!(
                            output.provenance.iter().any(|run| {
                                run.kind != Kind::Hidden
                                    && run.source.start < start + length
                                    && start + length <= run.source.end
                                    && !run.rendered.is_empty()
                            }),
                            "{stars}: {:?}",
                            output.provenance
                        );
                    }
                    for word in ["TODO", "NEXT", "FINISHED"] {
                        let start = source.rfind(&format!(" {word} ")).unwrap() + 1;
                        let range = start..start + word.len();
                        let visible = markers != super::KeywordMarkers::Replace;
                        if markers == super::KeywordMarkers::Replace {
                            assert!(output.provenance.iter().any(|run| {
                                run.kind == Kind::Replacement && run.source == range
                            }));
                        }
                        assert_eq!(
                            output.provenance.iter().any(|run| {
                                run.kind == Kind::Copied
                                    && run.source == range
                                    && output.text[run.rendered.clone()] == *word
                            }),
                            visible,
                            "{word}, {markers:?}, color={color}"
                        );
                        if visible {
                            for byte in range.clone() {
                                let point = document
                                    .position(byte, crate::document::Affinity::Before)
                                    .unwrap();
                                assert!(output.row_for_position(&document, 0, &point).is_some());
                            }
                            assert!(!output.provenance.iter().any(|run| {
                                run.kind == Kind::Hidden
                                    && run.source.start < range.end
                                    && range.start < run.source.end
                            }));
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn hidden_drawer_point_reconciles_to_a_visible_producer_boundary() {
        use super::{PositionRenderer, RenderOutput};
        use crate::document::{Affinity, OutlineDocument};
        let source = "* Heading\n:PROPERTIES:\n:ID: hidden-value\n:END:\nBody text\n";
        let path = Path::new("visibility.org");
        let document = OutlineDocument::from_source(crate::mode::mode_for(path), source, path);
        let point = document
            .position(source.find("hidden-value").unwrap(), Affinity::Before)
            .unwrap();
        // Production correspondence is opt-in through canonical converter facts;
        // the headless render_view helper deliberately supplies no position map.
        let projected = |show_drawers| {
            let mut renderer = PositionRenderer::default();
            renderer.set_conversion_facts(document.conversion_facts(), 0);
            let mut output = RenderOutput::default();
            renderer.render(
                &RenderInput {
                    source,
                    width: 80,
                    color: true,
                    folded: &Folds::new(),
                    show_drawers,
                    highlight_source_blocks: false,
                    layout: ParagraphLayout::for_mode(crate::mode::mode_for(path)),
                    literals: document.literals().view(0..source.len()),
                    todo: None,
                },
                &mut output,
            );
            output.index_rows();
            output.bind_positions(&document, 0);
            output
        };
        let hidden = projected(false);
        let target = hidden
            .nearest_visible_position(&document, 0, &point)
            .unwrap();
        assert_ne!(target.byte(), point.byte());
        assert_eq!(target.byte(), source.find("Body text").unwrap());
        assert_eq!(target.affinity(), Affinity::Before);
        assert!(hidden.row_for_position(&document, 0, &target).is_some());
        let shown = projected(true);
        assert_eq!(
            shown
                .nearest_visible_position(&document, 0, &point)
                .unwrap()
                .byte(),
            point.byte()
        );
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..32 {
                assert_eq!(
                    hidden
                        .nearest_visible_position(&document, 0, &point)
                        .unwrap()
                        .byte(),
                    target.byte()
                );
            }
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    fn plain_search_endpoint_resolves_after_hidden_markdown_markup() {
        use super::{PositionRenderer, RenderOutput};
        use crate::document::{Affinity, OutlineDocument};
        let source = "- needle **needle** [needle](https://example.com)\n";
        let path = Path::new("matches.md");
        let document = OutlineDocument::from_source(crate::mode::mode_for(path), source, path);
        let mut renderer = PositionRenderer::default();
        renderer.set_conversion_facts(document.conversion_facts(), 0);
        let mut output = RenderOutput::default();
        renderer.render(
            &RenderInput {
                source,
                width: 100,
                color: true,
                folded: &Folds::new(),
                show_drawers: false,
                highlight_source_blocks: false,
                layout: ParagraphLayout::for_mode(crate::mode::mode_for(path)),
                literals: document.literals().view(0..source.len()),
                todo: None,
            },
            &mut output,
        );
        output.index_rows();
        output.bind_positions(&document, 0);
        let plain = output.plain_row(0);
        let expected = [
            source.find("needle").unwrap() + "needle".len(),
            source.match_indices("needle").nth(1).unwrap().0 + "needle".len(),
            source.match_indices("needle").nth(2).unwrap().0 + "needle".len(),
        ];
        for (index, (start, _)) in plain.match_indices("needle").enumerate() {
            let end = start + "needle".len();
            let position = output
                .position_at_plain_byte_with_affinity(&document, 0, 0, end, Affinity::After)
                .expect("visible match endpoint has a source producer");
            assert_eq!(position.byte(), expected[index]);
            assert_eq!(position.affinity(), Affinity::After);
            assert!(output
                .positioned_boundary(&document, 0, &position)
                .is_some());
            assert!(output.mapped_boundary(&document, 0, &position).is_some());
            assert_eq!(output.row_for_position(&document, 0, &position), Some(0));
            assert_eq!(
                output.row_for_position_legacy(&document, 0, &position),
                Some(0)
            );
            assert!(output
                .plain_boundary_for_position_kind_legacy(&document, 0, &position, false)
                .is_none());
            assert_eq!(
                output.presented_boundary_for_position(&document, 0, &position),
                Some((0, end))
            );
        }
    }
    #[test]
    fn nearest_visible_position_uses_replacement_endpoints_and_blank_proofs() {
        use super::{
            provenance::{Kind, Run},
            RenderOutput,
        };
        use crate::document::{Affinity, OutlineDocument};
        let source = "aSECRET!!z\n";
        let path = Path::new("visibility.org");
        let document = OutlineDocument::from_source(crate::mode::mode_for(path), source, path);
        let mut output = RenderOutput {
            text: "a◆z\n".into(),
            provenance: vec![
                Run {
                    kind: Kind::Copied,
                    rendered: 0..1,
                    source: 0..1,
                },
                Run {
                    kind: Kind::Replacement,
                    rendered: 1..4,
                    source: 1..9,
                },
                Run {
                    kind: Kind::Copied,
                    rendered: 4..5,
                    source: 9..10,
                },
                Run {
                    kind: Kind::Copied,
                    rendered: 5..5,
                    source: 10..10,
                },
            ],
            ..RenderOutput::default()
        };
        output.index_rows();
        output.bind_positions(&document, 0);
        for (byte, expected, affinity) in [
            (2, 1, Affinity::Before),
            (8, 9, Affinity::After),
            (10, 10, Affinity::Before),
        ] {
            let point = document.position(byte, Affinity::Before).unwrap();
            let target = output
                .nearest_visible_position(&document, 0, &point)
                .unwrap();
            assert_eq!((target.byte(), target.affinity()), (expected, affinity));
        }
        let stale = OutlineDocument::from_source(crate::mode::mode_for(path), source, path);
        let point = stale.position(2, Affinity::Before).unwrap();
        assert!(output
            .nearest_visible_position(&document, 0, &point)
            .is_none());
        assert!(output
            .nearest_visible_position(
                &document,
                1,
                &document.position(2, Affinity::Before).unwrap()
            )
            .is_none());
    }
    #[test]
    fn drawers_reveal_keywords_and_plain_meta_without_changing_folds() {
        let source = "#+title: Metadata\n#+startup: overview\n#+caption: *typed caption*\n* Visible\n:PROPERTIES:\n:ID: ordinary\n:END:\nBody\n* meta\n:PROPERTIES:\n:ID: bookkeeping\n:END:\nMeta body\n* COMMENT secret\nSecret body\n";
        for width in [100, 54] {
            let normal = render_view(source, width, false, &Folds::new(), false);
            let shown = render_view(source, width, false, &Folds::new(), true);
            for text in [
                "#+title: Metadata",
                "#+startup: overview",
                "#+caption: *typed caption*",
                "bookkeeping",
                "Meta body",
                "Secret body",
            ] {
                assert!(!normal.text.contains(text), "{text}: {}", normal.text);
                assert!(shown.text.contains(text), "{text}: {}", shown.text);
            }
            assert!(shown
                .text
                .lines()
                .any(|line| line.trim() == "#+startup: overview"));
            assert_eq!(shown.source_lines[0], Some(1));
            assert_eq!(shown.source_lines[1], Some(2));
            assert!(shown.headings.iter().any(|heading| heading.title == "meta"));
            let mut folded = Folds::new();
            folded.set(source.find("* meta").unwrap(), Some(Fold::Subtree));
            let folded = render_view(source, width, false, &folded, true);
            assert!(folded
                .headings
                .iter()
                .any(|heading| heading.title == "meta"));
            assert!(!folded.text.contains("bookkeeping"));
            assert!(!folded.text.contains("Meta body"));
            assert!(folded.text.contains("ordinary"));
        }
    }

    #[test]
    fn shown_drawers_use_org_faces_for_delimiters_keys_values_and_dates() {
        let source = "* Card\n:PROPERTIES:\n:ID:       org:abc\n:ADDED:    [2026-09-25 Fri 13:57]\n:END:\n:LOGBOOK:\n- State \"DONE\" from [2019-12-17 Tue 15:06]\nCLOCK: [2026-09-25 Fri 13:57]\n:END:\n";
        let shown = render_view(source, 80, true, &Folds::new(), true).text;
        assert!(shown.contains("\x1b[38;2;98;104;110m:PROPERTIES:\x1b[0m"));
        assert!(shown.contains("\x1b[38;2;85;85;85m:ID:\x1b[0m"));
        assert!(shown.contains("\x1b[38;2;126;126;135m       org:abc"));
        assert!(shown.contains("\x1b[38;2;30;144;255m[2026-09-25 Fri 13:57]"));
        assert!(shown.contains("\x1b[38;2;98;104;110m:END:\x1b[0m"));
        assert!(shown.contains("\x1b[38;2;177;180;183m- State \"DONE\" from "));
        assert!(shown.contains("\x1b[38;2;177;180;183mCLOCK:\x1b[0m"));
        let plain = render_view(source, 80, false, &Folds::new(), true).text;
        assert!(!plain.contains("\x1b["));
    }

    /// Decode renderer face selections per visible character, so
    /// assertions concern styled text rather than a particular SGR placement.
    fn drawer_style(face: faces::FaceId) -> faces::FaceStyle {
        faces::FaceStyle {
            fg: face.fg,
            bg: face.bg,
            attrs: face.attrs,
        }
    }

    pub(super) fn drawer_face_chars(row: &str) -> Vec<(char, Option<faces::FaceStyle>)> {
        let mut rest = row;
        let mut face = faces::FaceStyle::default();
        let mut chars = Vec::new();
        while !rest.is_empty() {
            if rest.starts_with("\x1b[") {
                let end = rest.find('m').expect("complete SGR") + 1;
                let mut values = rest[2..end - 1]
                    .split(';')
                    .map(|value| value.parse::<u16>().expect("numeric renderer SGR"));
                while let Some(code) = values.next() {
                    match code {
                        0 => face = faces::FaceStyle::default(),
                        1 => face.attrs |= ov_render::Face::BOLD,
                        2 => face.attrs |= ov_render::Face::DIM,
                        3 => face.attrs |= ov_render::Face::ITALIC,
                        4 => face.attrs |= ov_render::Face::UNDERLINE,
                        7 => face.attrs |= ov_render::Face::REVERSE,
                        9 => face.attrs |= ov_render::Face::STRIKE,
                        22 => face.attrs &= !(ov_render::Face::BOLD | ov_render::Face::DIM),
                        23 => face.attrs &= !ov_render::Face::ITALIC,
                        24 => face.attrs &= !ov_render::Face::UNDERLINE,
                        27 => face.attrs &= !ov_render::Face::REVERSE,
                        29 => face.attrs &= !ov_render::Face::STRIKE,
                        39 => face.fg = None,
                        49 => face.bg = None,
                        38 | 48 => {
                            assert_eq!(values.next(), Some(2), "renderer uses RGB faces");
                            let rgb = [
                                values.next().unwrap() as u8,
                                values.next().unwrap() as u8,
                                values.next().unwrap() as u8,
                            ];
                            if code == 38 {
                                face.fg = Some(rgb);
                            } else {
                                face.bg = Some(rgb);
                            }
                        }
                        _ => panic!("unknown renderer SGR {code}"),
                    }
                }
                rest = &rest[end..];
            } else {
                let ch = rest.chars().next().unwrap();
                chars.push((ch, (face != faces::FaceStyle::default()).then_some(face)));
                rest = &rest[ch.len_utf8()..];
            }
        }
        chars
    }

    #[test]
    fn empty_properties_keep_faces_and_neighbor_source_mappings() {
        for opener in [":PROPERTIES:", ":properties:"] {
            let source = format!("* Card\n{opener}\n:original-file:\n:EMPTY:   \n:TEXT: retained value\n:LINK: [[https://example.invalid/c317][Neighbor link]] tail\n:DATE: [2026-10-03 Sat] tail\n:END:\nBody marker \\alpha.\n");
            for width in [100, 54] {
                let mut shown = render_view(&source, width, true, &Folds::new(), true);
                shown.index_rows();
                for line in 2..=8 {
                    let row = shown.row_for_line(line).expect("drawer line retained");
                    assert_eq!(shown.source_first_lines[row], Some(line));
                    assert_eq!(shown.source_lines[row], Some(line));
                    let plain = shown.plain_row(row);
                    let styled = drawer_face_chars(shown.row(row));
                    assert_eq!(styled.iter().map(|(ch, _)| ch).collect::<String>(), plain);
                    let trimmed = plain.trim_start();
                    let leading = plain.len() - trimmed.len();
                    if line == 2 || line == 8 {
                        assert!(
                            styled[leading..]
                                .iter()
                                .all(|(_, face)| *face == Some(drawer_style(faces::ORG_DRAWER))),
                            "line {line}: {plain:?} {styled:?}"
                        );
                    } else {
                        let key_end = trimmed[1..].find(':').unwrap() + 2;
                        assert!(
                            styled[leading..leading + key_end]
                                .iter()
                                .all(|(_, face)| *face
                                    == Some(drawer_style(faces::ORG_SPECIAL_KEYWORD))),
                            "{opener} line {line}: {plain}"
                        );
                        if line == 4 || line == 5 {
                            assert!(styled[leading + key_end..]
                                .iter()
                                .all(|(_, face)| *face
                                    == Some(drawer_style(faces::ORG_PROPERTY_VALUE))));
                        }
                        if line == 6 || line == 7 {
                            let token = if line == 6 {
                                "Neighbor link"
                            } else {
                                "[2026-10-03 Sat]"
                            };
                            let start = plain.find(token).unwrap();
                            let face = if line == 6 {
                                faces::LINK
                            } else {
                                faces::ORG_DATE
                            };
                            assert!(styled[start..start + token.len()]
                                .iter()
                                .all(|(_, actual)| *actual == Some(drawer_style(face))));
                            let tail = plain.find(" tail").unwrap();
                            assert!(styled[tail..]
                                .iter()
                                .all(|(_, face)| *face
                                    == Some(drawer_style(faces::ORG_PROPERTY_VALUE))));
                        }
                    }
                }
                assert_eq!(shown.links().len(), 1);
                let hit = &shown.links()[0];
                assert_eq!(
                    &source[hit.drawn.target.0..hit.drawn.target.1],
                    "https://example.invalid/c317"
                );
                assert_eq!(shown.source_first_lines[hit.row], Some(6));
                assert_eq!(
                    &shown.plain_row(hit.row)[hit.start..hit.end],
                    "Neighbor link"
                );
                let hidden = render_view(&source, width, true, &Folds::new(), false);
                assert_eq!(hidden.fallback.unwrap().what, "entity, latex or line break");
                assert!(
                    !hidden.text.contains("original-file")
                        && !hidden.text.contains("Neighbor link")
                );
                let plain = render_view(&source, width, false, &Folds::new(), true);
                assert!(plain.text.contains(":original-file:"));
                assert!(!plain.text.contains('\x1b'));
            }
        }
    }

    #[test]
    fn a_generic_drawer_does_not_take_property_faces() {
        let source = "* Card\n:NOTES:\n:original-file:\n:TEXT: retained value\n:END:\n";
        let mut shown = render_view(source, 54, true, &Folds::new(), true);
        shown.index_rows();
        for line in [3, 4] {
            let row = shown.row_for_line(line).unwrap();
            assert!(
                drawer_face_chars(shown.row(row))
                    .iter()
                    .all(|(_, face)| face.is_none()),
                "{:?} {:?}",
                shown.plain_row(row),
                drawer_face_chars(shown.row(row))
            );
        }
    }

    #[test]
    fn bare_urls_in_prose_take_the_link_face_and_stay_verbatim() {
        let source = "* Head\nSee https://x.org/a, then =https://v.org= and [[https://l.org][see https://m.org]].\n";
        let shown = render_view(source, 100, true, &Folds::new(), false).text;
        assert!(
            shown.contains("\x1b[1;4;38;2;81;175;239mhttps://x.org/a\x1b[0m, then"),
            "{shown:?}"
        );
        assert!(!shown.contains("39mhttps://v.org"), "{shown:?}");
        assert!(!shown.contains("39mhttps://m.org"), "{shown:?}");
        let plain = render_view(source, 100, false, &Folds::new(), false).text;
        assert!(plain.contains("See https://x.org/a, then"), "{plain}");
    }

    #[test]
    fn org_link_targets_are_colored_in_text_and_literal_blocks() {
        let source = "* Notes\nJump to <<anchor>>.\n#+begin_src sh\necho yes # (ref:sample_day)\n#+end_src\n";
        let shown = render_view(source, 100, true, &Folds::new(), false).text;
        assert!(shown.contains("\x1b[1;38;2;198;164;108m🏳\x1b[0m"));
        assert!(shown.contains("\x1b[38;2;198;164;108m(ref:sample_day)"));
        let plain = render_view(source, 100, false, &Folds::new(), false).text;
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
        let markdown = MARKDOWN_MODE.prepare(
            "Index foo\\[0] here.\n\nNext paragraph keeps spaces.\n",
            None,
        );
        let plain = render_view_with_layout(
            &markdown,
            80,
            false,
            &Folds::new(),
            false,
            ParagraphLayout {
                fill_column: 80,
                markdown: true,
                keywords: None,
                headings: HeadingDisplay::default(),
                decorations: Default::default(),
            },
            markdown.literal_view(),
        )
        .text;
        assert!(plain.contains("Next paragraph keeps spaces."), "{plain}");
    }

    #[test]
    fn markdown_fenced_org_and_prose_keywords_render_literally() {
        let markdown = MARKDOWN_MODE.prepare(
            "# Doc\n```org\n* fake\n#+end_src\n```\n#+TITLE stays\n",
            None,
        );
        let view = render_view_with_layout(
            &markdown,
            60,
            false,
            &Folds::new(),
            false,
            ParagraphLayout {
                fill_column: 60,
                markdown: true,
                keywords: None,
                headings: HeadingDisplay::default(),
                decorations: Default::default(),
            },
            markdown.literal_view(),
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
                [
                    super::with_bullets("{1} T").as_str(),
                    format!("Text a+b {shown}").as_str()
                ],
                "{plain}"
            );
        }
    }

    #[test]
    fn escaped_markdown_code_lines_get_no_bullets() {
        // Indented code inside a list item cannot become a block, so its
        // lines are escaped instead; they must stay literal.
        let markdown = MARKDOWN_MODE.prepare("- item\n\n      * x\n      - y\n", None);
        let plain = render_view_with_layout(
            &markdown,
            80,
            false,
            &Folds::new(),
            false,
            ParagraphLayout {
                fill_column: 80,
                markdown: true,
                keywords: None,
                headings: HeadingDisplay::default(),
                decorations: Default::default(),
            },
            markdown.literal_view(),
        )
        .text;
        assert!(plain.contains("* x"), "{plain}");
        assert!(plain.contains("- y"), "{plain}");
        assert!(!plain.contains("• x") && !plain.contains("– y"), "{plain}");
    }

    #[test]
    fn display_math_over_several_lines_is_converted_whole() {
        let source = "* Math\nThe energy is\n\\[\nE = mc^2 + \\frac{a}{\n b}\n\\]\nwhere m is mass and \\(x +\ny\\) inline.\n";
        let view = render_view(source, 80, false, &Folds::new(), false);
        let rows: Vec<_> = view.text.lines().map(str::trim).collect();
        assert_eq!(
            rows,
            [
                super::with_bullets("{1} Math").as_str(),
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
        let shown = render_view(source, 100, true, &Folds::new(), false).text;
        assert!(!shown.contains("\x1b[1;4;38;2;81;175;239mX_d"));
        assert!(shown.contains("\x1b[1;4;38;2;81;175;239mthe proof"));
    }

    #[test]
    fn property_drawer_link_uses_normal_link_face_and_description() {
        let source = "* Root\n:PROPERTIES:\n:ORIGINAL: [[id:org:sample][Sample]]\n:END:\n";
        let shown = render_view(source, 100, true, &Folds::new(), true).text;
        assert!(shown.contains("\x1b[1;4;38;2;81;175;239mSample\x1b[0m"));
        assert!(!shown.contains("(<id:org:sample>)"));
        let hidden = render_view(source, 100, true, &Folds::new(), false).text;
        assert!(!hidden.contains("Sample"));
    }

    fn org_rows(source: &str, width: usize) -> (String, Vec<String>) {
        let colored = render(source, width, true);
        let plain = ov_text::strip_ansi(&colored);
        assert_eq!(
            plain,
            render(source, width, false),
            "colour changes the text"
        );
        let rows = plain.lines().map(str::to_owned).collect();
        (colored, rows)
    }

    /// Plain text of the reference renderer, which draws whatever the fused
    /// pass refuses and is the code the linear-time tests below guard.
    fn reference_text(source: &str, width: usize) -> String {
        render_reference(&RenderInput {
            source,
            width,
            color: false,
            folded: &Folds::new(),
            show_drawers: false,
            highlight_source_blocks: true,
            layout: ParagraphLayout {
                fill_column: 80,
                markdown: false,
                keywords: None,
                headings: HeadingDisplay::default(),
                decorations: Decorations::Terminal,
            },
            literals: LiteralView::NONE,
            todo: None,
        })
        .text
    }

    fn markdown_view(source: &str, width: usize) -> String {
        let prepared = MARKDOWN_MODE.prepare(source, None);
        render_view_with_layout(
            &prepared,
            width,
            true,
            &Folds::new(),
            false,
            ParagraphLayout {
                fill_column: width,
                markdown: true,
                keywords: None,
                headings: HeadingDisplay::default(),
                decorations: Default::default(),
            },
            prepared.literal_view(),
        )
        .text
    }

    /// The trimmed, ANSI-stripped rows of Markdown `source` at 70 columns.
    fn markdown_rows(source: &str) -> Vec<String> {
        ov_text::strip_ansi(&markdown_view(source, 70))
            .lines()
            .map(|row| row.trim().to_owned())
            .collect()
    }

    /// The non-blank rows of Markdown `source` at 70 columns, without
    /// table rules.
    fn markdown_text_rows(source: &str) -> Vec<String> {
        markdown_rows(source)
            .into_iter()
            .filter(|row| !row.is_empty() && !row.starts_with('├'))
            .collect()
    }

    #[test]
    fn markdown_link_labels_keep_literals_and_table_cells() {
        use crate::document::{Escapes, OutlineDocument};
        let source = "# Use `$x$` and \\$z$\n\n[`$x$ *a* _b_ λ`](https://example.invalid/code) and **bold**.\n\n| Link | Other |\n|---|---|\n| [a\\|b](https://example.invalid/label) | end |\n";
        for escapes in [Escapes::Typed, Escapes::Dropped] {
            let document = OutlineDocument::from_source_with(
                &MARKDOWN_MODE,
                source,
                std::path::Path::new("n.md"),
                escapes,
            );
            for width in [100, 54] {
                for decorations in [Decorations::Terminal, Decorations::Plain] {
                    let mut view = render_view_with_layout(
                        &document,
                        width,
                        decorations != Decorations::Plain,
                        &Folds::new(),
                        false,
                        ParagraphLayout::for_mode(&MARKDOWN_MODE).with_decorations(decorations),
                        document.literals().view(0..document.len()),
                    );
                    let plain = ov_text::strip_ansi(&view.text);
                    assert!(plain.contains("$x$ *a* _b_ λ"), "{plain}");
                    let pipe = if escapes == Escapes::Typed {
                        "a\\|b"
                    } else {
                        "a|b"
                    };
                    let row = plain.lines().find(|row| row.contains(pipe)).unwrap();
                    if decorations == Decorations::Terminal {
                        assert_eq!(row.matches('│').count(), 3, "{row}");
                        if escapes == Escapes::Dropped {
                            assert!(plain.contains("and bold."), "{plain}");
                        }
                    } else {
                        assert_eq!(row.matches('|').count(), 4, "{row}");
                        assert_eq!(row.rsplit('|').nth(1).unwrap().trim(), "end", "{row}");
                    }
                    if decorations == Decorations::Plain {
                        continue;
                    }
                    view.index_rows();
                    for target in [
                        "https://example.invalid/code",
                        "https://example.invalid/label",
                    ] {
                        let hits: Vec<_> = view
                            .links()
                            .iter()
                            .filter(|hit| hit.drawn.target_text(&document) == target)
                            .collect();
                        assert!(!hits.is_empty(), "{target}: {plain}");
                        let expected_line = if target.ends_with("code") { 3 } else { 7 };
                        assert!(hits
                            .iter()
                            .all(|hit| view.source_lines[hit.row] == Some(expected_line)));
                    }
                }
            }
        }
    }

    #[test]
    fn markdown_inline_code_is_literal() {
        let source = "# Use `$H$` here\n\nMath `$PATH$ and $HOME$` here.\n\nLink `[[x][y]]` and target `<<t>>`.\n\n\
             Emphasis `*a* and _b_`, a/`x`, [`y`], **`z`**.\n\n\
             - Path `Job::spawn`; more: `a::b`.\n- term `x::y` :: desc\n\n\
             | Form | Example |\n|---|---|\n| Link | `[[f:p][label]]` |\n| Math | `<<a>>` `$x$` |\n\n\
             Wrapped `code\nspan $a$` end.\n";
        // Hidden markers: the code as typed, without its backticks.
        let rows = markdown_rows(source);
        for shown in [
            "{1} Use $H$ here",
            "Math $PATH$ and $HOME$ here.",
            "Link [[x][y]] and target <<t>>.",
            "Emphasis *a* and _b_, a/x, [y], z.",
            "– Path Job::spawn; more: a::b.",
            "– term x::y :: desc",
            "│ Link │ [[f:p][label]] │",
            "│ Math │ <<a>> $x$      │",
            "Wrapped code span $a$ end.",
        ] {
            assert!(
                rows.iter().any(|row| *row == super::with_bullets(shown)),
                "{shown}: {rows:#?}"
            );
        }
        faces::show_emphasis_markers();
        let rows = markdown_rows(source);
        faces::activate(&[]);
        for shown in [
            "{1} Use $H$ here",
            "Math `$PATH$ and $HOME$` here.",
            "Link `[[x][y]]` and target `<<t>>`.",
            "Emphasis `*a* and _b_`, a/`x`, [`y`], *`z`*.",
            "– Path `Job::spawn`; more: `a::b`.",
            "– term `x::y` :: desc",
            "│ Link │ `[[f:p][label]]` │",
            "│ Math │ `<<a>>` `$x$`    │",
            "Wrapped `code span $a$` end.",
        ] {
            assert!(
                rows.iter().any(|row| *row == super::with_bullets(shown)),
                "{shown}: {rows:#?}"
            );
        }
    }

    #[test]
    fn markdown_markers_and_code_fences_follow_the_theme() {
        let source = "# Head `x`\n\nSome **strong**, *em* and `code` and `` a`b `` here.\n\n\
                      | `ls` | x |\n|---|---|\n| y | z |\n";
        let colored = markdown_view(source, 70);
        let rows = markdown_rows(source);
        for shown in [
            "{1} Head x",
            "Some strong, em and code and a`b here.",
            "│ ls │ x │",
            "│ y  │ z │",
        ] {
            assert!(
                rows.iter().any(|row| *row == super::with_bullets(shown)),
                "{shown}: {rows:#?}"
            );
        }
        assert!(!colored.contains(MARKER.ansi), "{colored:?}");
        // Code spans are in the code face, their text as typed.
        assert!(colored.contains(&format!("{}a`b\x1b[0m", faces::ORG_CODE)));

        crate::tui::faces::show_emphasis_markers();
        let colored = markdown_view(source, 70);
        let rows = markdown_rows(source);
        for shown in [
            "{1} Head x",
            // Shown markers are the Org ones the projection wrote.
            "Some *strong*, /em/ and `code` and `` a`b `` here.",
            "│ `ls` │ x │",
            "│ y    │ z │",
        ] {
            assert!(
                rows.iter().any(|row| *row == super::with_bullets(shown)),
                "{shown}: {rows:#?}"
            );
        }
        assert!(colored.contains(&format!(
            "{MARKER}`\x1b[0m{}code\x1b[0m{MARKER}`\x1b[0m",
            faces::ORG_CODE
        )));
        crate::tui::faces::activate(&[]);
    }

    #[test]
    fn markdown_escaped_characters_show_without_backslashes() {
        let rows = markdown_rows(
            "# A \\*b\\*\n\nEscaped \\*not em\\* and \\_u\\_ and \\$5 and \\$6 and \\<<t\\>> and \\[\\[x\\]\\].\n\n\
             \\- not a bullet\n\n\\* not a heading\n\n1\\. not an item\n\na \\\\[x\\\\] b\n",
        );
        for shown in [
            "{1} A *b*",
            "Escaped *not em* and _u_ and $5 and $6 and <<t>> and [[x]].",
            "- not a bullet",
            "* not a heading",
            "1. not an item",
            "a \\[x\\] b",
        ] {
            assert!(
                rows.iter().any(|row| *row == super::with_bullets(shown)),
                "{shown}: {rows:#?}"
            );
        }
    }

    #[test]
    fn markdown_emphasis_follows_markdown_semantics() {
        let source = "A *italic* and _under_ and **bold** and __bold2__ and ~~strike~~ and \
                      ***both*** and `code`.\n";
        let colored = markdown_view(source, 100);
        assert_eq!(
            markdown_text_rows(source),
            ["A italic and under and bold and bold2 and strike and both and code."]
        );
        for styled in [
            "\x1b[3mitalic\x1b[0m",
            "\x1b[3munder\x1b[0m",
            "\x1b[1mbold\x1b[0m",
            "\x1b[1mbold2\x1b[0m",
            "\x1b[9mstrike\x1b[0m",
        ] {
            assert!(colored.contains(styled), "{styled}: {colored:?}");
        }
        // Bold and italic together nest, whichever way pulldown orders them.
        assert!(
            colored.contains("\x1b[3m\x1b[1mboth\x1b[0m")
                || colored.contains("\x1b[1m\x1b[3mboth\x1b[0m"),
            "{colored:?}"
        );
    }

    #[test]
    fn markdown_keeps_org_only_markup_as_text() {
        let source = "Paths /usr/local/ and +plus+ and =eq= and a_b_c and x*y*z, 2 * 3 * 4.\n\n\
                      A *a/b* and **c +d+ e** and *a/ b* here.\n\n\
                      | /x/ | +y+ |\n|---|---|\n| =z= | *w* |\n";
        let colored = markdown_view(source, 100);
        assert_eq!(
            markdown_text_rows(source),
            [
                "Paths /usr/local/ and +plus+ and =eq= and a_b_c and x*y*z, 2 * 3 * 4.",
                "A a/b and c +d+ e and a/ b here.",
                "│ /x/ │ +y+ │",
                "│ =z= │ w   │",
            ]
        );
        // Only the Markdown emphasis is styled: no italics for the slash
        // forms, no strike for `+plus+`, no verbatim face for `=eq=`.
        assert!(colored.contains("\x1b[3ma/b\x1b[0m"), "{colored:?}");
        assert!(colored.contains("\x1b[1mc +d+ e\x1b[0m"), "{colored:?}");
        assert!(colored.contains("\x1b[3ma/ b\x1b[0m"), "{colored:?}");
        assert!(!colored.contains("\x1b[9m"), "{colored:?}");
        assert!(!colored.contains("usr\x1b"), "{colored:?}");
    }

    #[test]
    fn markdown_emphasis_org_cannot_express_shows_as_typed() {
        // Org needs a space or punctuation outside the markers, and no
        // line break inside them; Markdown's delimiters then stay as typed.
        let rows = markdown_text_rows("a **bold**text and \"*q*\" and *two\nlines* end.\n");
        assert_eq!(rows, ["a **bold**text and \"*q*\" and *two lines* end."]);
    }

    #[test]
    fn markdown_plain_rows_keep_every_marker_as_typed() {
        let source = "A *i* _u_ **b** ~~s~~ ***x*** /a/ +p+ =v=.\n";
        let plain = plain_markdown_rows(source, crate::document::Escapes::Typed);
        assert!(
            plain.contains("A *i* _u_ **b** ~~s~~ ***x*** /a/ +p+ =v=."),
            "{plain:?}"
        );
    }

    #[test]
    fn markdown_lone_pipe_line_is_prose_and_a_delimited_table_is_a_table() {
        let rows = markdown_rows("Before.\n\n| x |\n\n| a | b |\n|---|---|\n| 1 | 2 |\n");
        assert!(rows.iter().any(|row| row == "| x |"), "{rows:#?}");
        assert!(rows.iter().any(|row| row == "│ a │ b │"), "{rows:#?}");
    }

    #[test]
    fn markdown_table_link_destination_pipes_stay_in_one_cell() {
        let source = "| Link | Meaning |\n| --- | --- |\n\
                      | [jump](https://example.invalid/a\\|b) | destination |\n\
                      | [one](https://example.invalid/x) [two](https://example.invalid/c\\|d) | next |\n";
        assert_eq!(
            markdown_rows(source),
            [
                "│ Link    │ Meaning     │",
                "├─────────┼─────────────┤",
                "│ jump    │ destination │",
                "│ one two │ next        │",
            ]
        );
    }

    const MARKER: crate::tui::faces::FaceId = super::ORG_MARKER_COLOR;

    #[test]
    fn org_emphasis_markers_show_in_the_marker_face_when_the_theme_shows_them() {
        crate::tui::faces::show_emphasis_markers();
        let source = "* Title *bold* rest\n=verb= ~code~ *bold* _under_ +strike+ *a _u_ b*.\n";
        let (colored, rows) = org_rows(source, 100);
        assert!(rows[0].contains("Title *bold* rest"), "{rows:?}");
        assert!(
            rows[1].contains("=verb= ~code~ *bold* _under_ +strike+ *a _u_ b*."),
            "{rows:?}"
        );
        // Markers are in the marker face; the text between keeps its face.
        assert!(colored.contains(&format!(
            "{MARKER}*\x1b[0m{}bold\x1b[0m{MARKER}*\x1b[0m",
            faces::BOLD
        )));
        assert!(colored.contains(&format!("{MARKER}=\x1b[0m{}verb", faces::ORG_VERBATIM)));
        // A nested span's markers keep the outer face under the marker colour.
        assert!(colored.contains(&format!(
            "a {MARKER}_\x1b[0m{}{}u",
            faces::BOLD,
            faces::UNDERLINE
        )));
        // A heading keeps its face after an emphasis span.
        let heading = super::heading_style(1, false);
        assert!(colored.contains(&format!("{MARKER}*\x1b[0m{heading} rest")));
        crate::tui::faces::activate(&[]);
    }

    #[test]
    fn org_emphasis_markers_are_hidden_by_default() {
        let source =
            "* Title *bold* rest\n=verb= ~code~ *bold* _under_ +strike+ *a _u_ b* `tick`.\n\n\
                      | *b* | =x= |\n|-----+-----|\n| c   | y   |\n";
        let (colored, rows) = org_rows(source, 100);
        assert_eq!(
            rows[0],
            super::with_bullets("{1} Title bold rest"),
            "{rows:?}"
        );
        assert_eq!(
            rows[1].trim(),
            "verb code bold under strike a u b tick.",
            "{rows:?}"
        );
        assert!(!colored.contains(MARKER.ansi), "{colored:?}");
        // The text keeps its faces.
        assert!(colored.contains(&format!("{}bold\x1b[0m", faces::BOLD)));
        assert!(colored.contains(&format!("{}verb\x1b[0m", faces::ORG_VERBATIM)));
        assert!(colored.contains(&format!("{}tick\x1b[0m", faces::ORG_CODE)));
        let heading = super::heading_style(1, false);
        assert!(colored.contains(&format!("bold\x1b[0m{heading} rest")));
        // Table columns are as wide as the shown text.
        assert!(
            rows.iter().any(|row| row.trim() == "│ b │ x │"),
            "{rows:#?}"
        );
        assert!(
            rows.iter().any(|row| row.trim() == "│ c │ y │"),
            "{rows:#?}"
        );
        // Text that only looks like markup keeps its characters: slashes
        // are not emphasis, code shows its content as typed, and a span
        // overlapping a slash pair hides only its own markers.
        let (_, rows) = org_rows(
            "Paths /usr/bin/env and /not italic/, ~a *b* c~, =x_{1} *y*= and /a *b/ c*.\n",
            100,
        );
        assert_eq!(
            rows[0].trim(),
            "Paths /usr/bin/env and /not italic/, a *b* c, x_{1} *y* and /a b/ c.",
            "{rows:?}"
        );
    }

    #[test]
    fn heading_links_take_the_link_face_and_the_heading_resumes() {
        let link = "\x1b[1;4;38;2;81;175;239m";
        let heading = super::heading_style(2, false);
        // Org: a bracket link and a bare URL inside a heading.
        let org = render(
            "* A\n** Head [[https://x.org][site]] https://y.org end\n",
            100,
            true,
        );
        assert!(
            org.contains(&format!("{link}site\x1b[0m{heading} ")),
            "{org:?}"
        );
        assert!(
            org.contains(&format!("{link}https://y.org\x1b[0m{heading} end")),
            "{org:?}"
        );
        // Markdown: a bare URL, then the heading face again.
        let markdown = markdown_view("# A\n## Head https://y.org end\n", 100);
        assert!(
            markdown.contains(&format!("{link}https://y.org\x1b[0m{heading} end")),
            "{markdown:?}"
        );
    }

    #[test]
    fn org_markers_wrap_and_align_like_text() {
        let source = "Words before a *strongly emphasised phrase that must wrap* and after.\n\n| *b* | =x= |\n|-----+-----|\n| longer cell | y |\n";
        // Hidden markers: the text wraps and aligns as shown.
        let (_, rows) = org_rows(source, 30);
        let text: Vec<_> = rows.iter().map(|row| row.trim()).collect();
        assert!(text.contains(&"Words before a strongly"), "{rows:?}");
        let table: Vec<_> = rows.iter().filter(|row| row.contains('│')).collect();
        assert!(table[0].contains("│ b           │ x │"), "{table:?}");
        assert_eq!(visible_width(table[0]), visible_width(table[1]));

        faces::show_emphasis_markers();
        let (_, rows) = org_rows(source, 30);
        faces::activate(&[]);
        for row in &rows {
            assert!(visible_width(row) <= 30, "{row:?} in {rows:?}");
        }
        let text: Vec<_> = rows.iter().map(|row| row.trim()).collect();
        assert!(
            text.iter().any(|row| row.ends_with("*strongly")),
            "{rows:?}"
        );
        assert!(text.iter().any(|row| row.contains("wrap*")), "{rows:?}");
        let table: Vec<_> = rows.iter().filter(|row| row.contains('│')).collect();
        assert_eq!(table.len(), 2, "{rows:?}");
        assert!(table[0].contains("│ *b*         │ =x= │"), "{table:?}");
        assert_eq!(visible_width(table[0]), visible_width(table[1]));
    }

    #[test]
    fn org_slashes_are_plain_text_and_markdown_slashes_too() {
        let (colored, rows) = org_rows("A /path/ and /not italic/ here.\n", 80);
        assert!(rows[0].contains("A /path/ and /not italic/ here."));
        assert!(!colored.contains("\x1b[3m"));
        // Markdown slashes are text as well; only its `*em*` is italic.
        let markdown = markdown_view("A /slash/ word and *em*.\n", 80);
        assert!(
            markdown.contains("A /slash/ word and \x1b[3mem\x1b[0m."),
            "{markdown:?}"
        );
    }

    #[test]
    fn org_markup_overlapping_slashes_survives() {
        faces::show_emphasis_markers();
        let (colored, rows) = org_rows("A /a *b/ c* d.\n\nx /=v=/ y /p/ z\n", 80);
        faces::activate(&[]);
        assert!(rows[0].contains("A /a *b/ c* d."), "{rows:?}");
        assert!(colored.contains("\x1b[1mb/ c\x1b[0m"), "{colored:?}");
        // Plain slashes still show as typed, with no italics.
        assert!(!colored.contains("\x1b[3m"), "{colored:?}");
        // Emacs finds no verbatim after a slash, so `/=v=/` stays as typed.
        assert!(rows[2].contains("x /=v=/ y /p/ z"), "{rows:?}");
    }

    #[test]
    fn source_block_rows_keep_their_border_around_emoji_clusters() {
        let hearts = "\u{2764}\u{fe0f}".repeat(10);
        let family = "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}";
        let source = format!(
            "#+begin_src rust\nlet x = \"{hearts}\"; // ok\nlet f = \"{family} done\";\n#+end_src\n"
        );
        let rows = render_view(&source, 60, false, &Folds::new(), false).text;
        let rows: Vec<&str> = rows
            .lines()
            .filter(|row| row.contains('│') || row.contains('╭') || row.contains('╰'))
            .collect();
        assert_eq!(rows.len(), 4, "{rows:?}");
        let width = visible_width(rows[0]);
        for row in &rows {
            assert_eq!(visible_width(row), width, "{row:?}");
            assert!(row.ends_with(['╮', '│', '╯']), "{row:?}");
        }
    }

    /// A line with each kind of wide glyph a frame must measure as the
    /// terminal draws it: selector 16 emoji, a joined family, CJK and a skin
    /// tone.
    fn wide_glyph_line() -> String {
        let hearts = "\u{2764}\u{fe0f}".repeat(10);
        let family = "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}";
        format!("let x = \"{hearts}\"; {family} 漢字かな混じり文 \u{1f44d}\u{1f3fd} ok")
    }

    /// The framed rows of `source` rendered at 100 and at 54 columns (where
    /// the line wraps), with drawers shown; each row must be as wide as the
    /// frame's top edge and end in its right border.
    fn assert_frame_holds_around_wide_glyphs(source: &str, first: char, last: char) {
        for width in [100, 54] {
            let text = render_view(source, width, false, &Folds::new(), true).text;
            let rows: Vec<&str> = text
                .lines()
                .filter(|row| row.trim_start().starts_with(['│', '╭', '╰']))
                .collect();
            assert!(
                rows.iter().any(|row| row.contains('\u{fe0f}')),
                "{width}: {rows:?}"
            );
            let top = visible_width(rows[0]);
            for row in &rows {
                assert_eq!(visible_width(row), top, "{width}: {row:?}");
                assert!(row.ends_with([first, '│', last]), "{width}: {row:?}");
            }
        }
    }

    #[test]
    fn source_block_frame_holds_around_wide_glyphs() {
        let line = wide_glyph_line();
        let source = format!("#+begin_src rust\n{line}\n#+end_src\n");
        assert_frame_holds_around_wide_glyphs(&source, '╮', '╯');
    }

    #[test]
    fn example_block_frame_holds_around_wide_glyphs() {
        let line = wide_glyph_line();
        // The user's case: C67's repro, a source block quoted in an example.
        let source =
            format!("#+begin_example\n,#+begin_src rust\n{line}\n,#+end_src\n#+end_example\n");
        assert_frame_holds_around_wide_glyphs(&source, '╮', '╯');
    }

    #[test]
    fn quote_block_frame_holds_around_wide_glyphs() {
        let line = wide_glyph_line();
        let source = format!("#+begin_quote\n{line}\n#+end_quote\n");
        assert_frame_holds_around_wide_glyphs(&source, '╮', '╯');
    }

    #[test]
    fn verse_block_frame_holds_around_wide_glyphs() {
        let line = wide_glyph_line();
        let source = format!("#+begin_verse\n{line}\n#+end_verse\n");
        assert_frame_holds_around_wide_glyphs(&source, '╮', '╯');
    }

    #[test]
    fn drawer_rows_fit_around_wide_glyphs() {
        // Drawers have no frame: their rows must fit the width.
        let line = wide_glyph_line();
        let source = format!("* H\n:PROPERTIES:\n:X: {line}\n:END:\n:LOGBOOK:\n- {line}\n:END:\n");
        assert_rows_fit_around_wide_glyphs(&source);
    }

    #[test]
    fn table_columns_hold_around_wide_glyphs() {
        let hearts = "\u{2764}\u{fe0f}".repeat(10);
        let line = wide_glyph_line();
        let source = format!("| a | {hearts} |\n| {line} | \u{1f44d}\u{1f3fd} b |\n");
        assert_frame_holds_around_wide_glyphs(&source, '│', '│');
    }

    /// The rows of `source` rendered at 100 and 54 columns, drawers shown,
    /// each no wider than the window.
    fn assert_rows_fit_around_wide_glyphs(source: &str) {
        for width in [100, 54] {
            let text = render_view(source, width, false, &Folds::new(), true).text;
            let rows: Vec<&str> = text.lines().filter(|row| !row.trim().is_empty()).collect();
            assert!(rows.iter().any(|row| row.contains('\u{fe0f}')), "{rows:?}");
            for row in rows {
                assert!(visible_width(row) <= width, "{width}: {row:?}");
            }
        }
    }

    #[test]
    fn center_block_rows_fit_around_wide_glyphs() {
        let line = wide_glyph_line();
        let source = format!("#+begin_center\n{line}\n#+end_center\n");
        assert_rows_fit_around_wide_glyphs(&source);
    }

    #[test]
    fn org_backticks_are_code_in_paragraphs_and_list_items_only() {
        // With markers shown, so the backticks in each place are visible.
        faces::show_emphasis_markers();
        let code = "\x1b[38;2;255;211;155m";
        let source = "* Head `h`\nSee `p` and `a *b* c`.\n- item `i`\n  more `m`\n\n| `t` |\n: fixed `f`\n#+begin_quote\nquote `q`\n#+end_quote\nLink `[[x][y]]`.\n";
        let (colored, rows) = org_rows(source, 80);
        for text in ["`p`", "`a *b* c`", "`i`", "`m`", "`h`", "`t`", "`f`", "`q`"] {
            assert!(
                rows.iter().any(|row| row.contains(text)),
                "{text} in {rows:?}"
            );
        }
        for inside in ["p", "a *b* c", "i", "m"] {
            assert!(
                colored.contains(&format!("{MARKER}`\x1b[0m{code}{inside}\x1b[0m{MARKER}`")),
                "{inside}"
            );
        }
        for outside in ["h", "t", "f", "q"] {
            assert!(
                !colored.contains(&format!("{code}{outside}\x1b[0m")),
                "{outside}"
            );
        }
        // A backtick span never hides a link.
        assert!(rows.iter().any(|row| row.contains("Link `y`.")), "{rows:?}");
        faces::activate(&[]);
        assert!(!markdown_view("A `c` span.\n", 80).contains(MARKER.ansi));
    }

    #[test]
    fn org_line_of_many_backtick_spans_renders_in_linear_time() {
        // Every span is a nested range, so a renderer that walks all of the
        // line's spans for each one takes minutes here; the indexed one takes
        // a fraction of a second.
        faces::show_emphasis_markers();
        crate::alloc_count::assert_linear_time("backtick spans", 50_000, |spans| {
            let source = format!("{}\n", "` `x ".repeat(spans));
            let (_, rows) = org_rows(&source, 100);
            assert!(rows.iter().any(|row| row.contains("` `x ` `x")), "{rows:?}");
        });
        crate::alloc_count::assert_linear_time("backtick spans, reference", 12_500, |spans| {
            let source = format!("{}\n", "` `x ".repeat(spans));
            assert!(reference_text(&source, 100).contains("` `x ` `x"));
        });
        faces::activate(&[]);
    }

    /// Every node's kind and range in a parse, tokens included.
    fn parse_shape(text: &str) -> Vec<(orgize::SyntaxKind, usize, usize)> {
        use orgize::rowan::ast::AstNode;
        let config = orgize::ParseConfig {
            use_sub_superscript: orgize::config::UseSubSuperscript::Brace,
            ..Default::default()
        };
        config
            .parse(text)
            .document()
            .syntax()
            .descendants_with_tokens()
            .map(|element| {
                let range = element.text_range();
                (element.kind(), range.start().into(), range.end().into())
            })
            .collect()
    }

    #[test]
    fn masking_unclosed_markers_keeps_the_parse_tree() {
        // Text in which every marker, bracket and line shape meets every
        // other, so a mask that changed orgize's tree would show.
        let alphabet: Vec<&str> = vec![
            "*",
            "/",
            "+",
            "=",
            "~",
            "_",
            "a",
            "b",
            "1",
            " ",
            " ",
            "\n",
            "\n",
            "[",
            "]",
            "<",
            ">",
            "|",
            "-",
            ":",
            ".",
            "(",
            ")",
            "{",
            "}",
            "#",
            "\\",
            "$",
            "^",
            "\t",
            "@",
            "#+begin_src ",
            "#+end_src",
            "\n* H ",
            ":PROPERTIES:",
            ":END:",
            "<2024-01-01 +1w>",
            "[[*h][",
            "]]",
            "[fn:1:",
            "- ",
            "1. ",
            "src_a{",
            "{{{m(",
            "\\alpha",
            "\n\n",
            "=>",
            "#+title: ",
            "#+begin_example",
            "CLOCK: ",
            "[1/2]",
            "+1w",
            "file:/a/b",
        ];
        let mut state = 0x2545_f491_4f6c_dd1d_u64;
        let mut masked_cases = 0;
        for _ in 0..40_000 {
            let mut text = String::new();
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            for _ in 0..(state % 60) + 3 {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                text.push_str(alphabet[(state % alphabet.len() as u64) as usize]);
            }
            if let Some(masked) = super::mask_unclosed_markers(&text) {
                masked_cases += 1;
                assert_eq!(text.len(), masked.len());
                assert_eq!(parse_shape(&text), parse_shape(&masked), "{text:?}");
            }
        }
        assert!(masked_cases > 1000, "{masked_cases}");
        for (path, bytes) in [
            crate::test_fixtures::fixture!("README.md"),
            crate::test_fixtures::fixture!("tests/corpus/agents-guide.md"),
            crate::test_fixtures::fixture!("tests/corpus/performance.org"),
            crate::test_fixtures::fixture!("notes/C1/report--code-review-2026-09-28.org"),
        ] {
            let text = std::str::from_utf8(bytes).unwrap();
            let masked = super::mask_unclosed_markers(text);
            assert_eq!(
                parse_shape(text),
                parse_shape(masked.as_deref().unwrap_or(text)),
                "{path}"
            );
        }
    }

    #[test]
    fn masking_unclosed_markers_masks_only_what_cannot_close() {
        let mask = |text: &str| super::mask_unclosed_markers(text);
        assert_eq!(mask("*a *a *a").as_deref(), Some("*a xa xa"));
        assert_eq!(mask("a /b/ c"), None);
        assert_eq!(mask("*a b*"), None);
        // A column-0 star may head a headline; a table row holds rules.
        assert_eq!(mask("** Head"), None);
        assert_eq!(mask("|-+-|"), None);
        // A closer more than one line away is out of orgize's reach.
        assert_eq!(mask("x =a\n\nb= c").as_deref(), Some("x xa\n\nb= c"));
        assert_eq!(mask("x =a\nb= c"), None);
        assert_eq!(mask("<2024-01-01 +1w>"), None);
    }

    #[test]
    fn org_line_of_unclosed_markers_renders_in_linear_time() {
        crate::alloc_count::assert_linear_time("unclosed markers", 30_000, |repeats| {
            let source = format!("{}\n", "*a /b +c =d ~e _f ".repeat(repeats));
            let (_, rows) = org_rows(&source, 100);
            assert!(rows.iter().any(|row| row.contains("*a /b +c =d ~e _f")));
        });
        crate::alloc_count::assert_linear_time("unclosed markers, reference", 800, |repeats| {
            let source = format!("{}\n", "*a /b +c =d ~e _f ".repeat(repeats));
            assert!(reference_text(&source, 100).contains("*a /b +c =d ~e _f"));
        });
    }

    #[test]
    fn org_paragraph_of_italics_hiding_markup_renders_in_linear_time() {
        // Each italic span holds an opener that its paragraph never closes
        // and the paragraph has no blank line, so a search for the
        // paragraph's end from every span takes quadratic time.
        crate::alloc_count::assert_linear_time("italic spans", 20_000, |spans| {
            let source = format!("{}\n", "/a *b/ c ".repeat(spans));
            let (_, rows) = org_rows(&source, 100);
            assert!(
                rows.iter().any(|row| row.contains("/a *b/ c /a *b/ c")),
                "{rows:?}"
            );
        });
        crate::alloc_count::assert_linear_time("italic spans, reference", 1_000, |spans| {
            let source = format!("{}\n", "/a *b/ c ".repeat(spans));
            assert!(reference_text(&source, 100).contains("/a *b/ c /a *b/ c"));
        });
    }

    #[test]
    fn org_braced_scripts_render_and_bare_underscores_stay() {
        let source = "* H_{2}O\nx_1 and x_{12}, y^{2}, e^{-i}, z^{Q}, v_{\\alpha}.\n\n| a^{n} |\n";
        let (colored, rows) = org_rows(source, 80);
        assert!(rows[0].contains("H₂O"), "{rows:?}");
        assert!(
            rows[1].contains("x_1 and x₁₂, y², e⁻ⁱ, zQ, vα."),
            "{rows:?}"
        );
        assert!(rows.iter().any(|row| row.contains("│ aⁿ │")), "{rows:?}");
        assert!(colored.contains(&format!("z{}Q\x1b[0m", super::ORG_SUPERSCRIPT_COLOR)));
        assert!(colored.contains(&format!("v{}α\x1b[0m", super::ORG_SUBSCRIPT_COLOR)));
        let markdown = ov_text::strip_ansi(&markdown_view("x_{1} y^{2}\n", 80));
        assert!(markdown.contains("x_{1} y^{2}"), "{markdown}");
    }

    #[test]
    fn org_entities_render_as_glyphs() {
        let source = "* \\alpha heading\n\\alpha, \\beta{} and \\to x, \\nbsp{}y, \\notanentity.\n\n| \\pi |\n";
        let (_, rows) = org_rows(source, 80);
        assert!(rows[0].contains("α heading"), "{rows:?}");
        assert!(
            rows[1].contains("α, β and → x, \u{a0}y, \\notanentity."),
            "{rows:?}"
        );
        assert!(rows.iter().any(|row| row.contains("│ π │")), "{rows:?}");
        let markdown = ov_text::strip_ansi(&markdown_view("A \\alpha here.\n", 80));
        assert!(markdown.contains("\\alpha"), "{markdown}");
    }

    const LONG_HEADING: &str =
        "* TODO [#A] Alpha bravo charlie delta echo foxtrot golf hotel :one:two:\nbody\n** Next\n";

    fn plain_rows(source: &str, width: usize) -> (super::RenderOutput, Vec<String>) {
        let view = render_view(source, width, true, &Folds::new(), false);
        let rows = view.text.lines().map(ov_text::strip_ansi).collect();
        (view, rows)
    }

    #[test]
    fn very_deep_nesting_keeps_titles_and_body_words_at_30_columns() {
        let source: String = (1..=59)
            .map(|level| format!("{} Level {level}\ntext at {level}\n", "*".repeat(level)))
            .collect();
        let (_, rows) = plain_rows(&source, 30);
        assert!(rows.iter().all(|row| visible_width(row) <= 30), "{rows:?}");
        for level in [10, 30, 59] {
            assert!(
                rows.iter()
                    .any(|row| row.trim() == format!("text at {level}")),
                "text at {level}: {rows:?}"
            );
            assert!(
                rows.iter()
                    .any(|row| row.ends_with(&format!("Level {level}"))),
                "Level {level}: {rows:?}"
            );
        }
    }

    #[test]
    fn a_list_item_breaks_a_word_wider_than_the_row() {
        let path = "/home/tavis/src/org-view/.claude/worktrees/very/long/path/to/file.rs";
        let source = format!("* H\n- file: {path}\n");
        let (view, rows) = plain_rows(&source, 30);
        assert!(rows.iter().all(|row| visible_width(row) <= 30), "{rows:?}");
        assert!(rows.len() > 4, "{rows:?}");
        // Every row of the item, broken word included, maps to its source line.
        assert!(view.source_lines[1..rows.len()]
            .iter()
            .all(|line| *line == Some(2)));
        assert!(view.source_first_lines[1..rows.len()]
            .iter()
            .all(|line| *line == Some(2)));
        let joined: String = rows[1..]
            .iter()
            .map(|row| row.trim())
            .collect::<Vec<_>>()
            .join("");
        assert!(joined.replace(' ', "").contains(path), "{rows:?}");
    }

    #[test]
    fn a_paragraph_breaks_a_word_wider_than_the_row_and_shows_all_of_it() {
        let word = "x".repeat(20_000);
        let source = format!("* H\n{word}\n");
        let (view, rows) = plain_rows(&source, 54);
        assert!(rows.iter().all(|row| visible_width(row) <= 54), "{rows:?}");
        let joined: String = rows[1..].iter().map(|row| row.trim()).collect();
        assert_eq!(joined, word);
        assert!(view.source_lines[1..rows.len()]
            .iter()
            .all(|line| *line == Some(2)));
    }

    #[test]
    fn a_long_heading_wraps_under_its_title_at_54_columns() {
        let (view, rows) = plain_rows(LONG_HEADING, 54);
        let bullet = super::heading_bullet(1, super::Decorations::default());
        let child_bullet = super::heading_bullet(2, super::Decorations::default());
        assert_eq!(
            rows[..4],
            [
                format!("{bullet} TODO [#A] Alpha bravo charlie delta echo foxtrot"),
                format!(
                    "{:width$}golf hotel :one:two:",
                    "",
                    width = visible_width(bullet) + 11
                ),
                String::from("  body"),
                format!("*{child_bullet} Next"),
            ],
            "{rows:?}"
        );
        assert_eq!(view.source_lines[..4], [Some(1), Some(1), Some(2), Some(3)]);
        assert_eq!(
            view.source_first_lines[..4],
            [Some(1), Some(1), Some(2), Some(3)]
        );
        assert_eq!(view.headings[0].row, 0);
        assert_eq!(view.headings[1].row, 3);
        assert!(rows.iter().all(|row| visible_width(row) <= 54), "{rows:?}");
    }

    #[test]
    fn a_long_heading_wraps_with_a_capped_indent_at_30_columns() {
        let (view, rows) = plain_rows(LONG_HEADING, 30);
        // The continuation hangs under the title, after the bullet and
        // the keyword and priority.
        let indent = " ".repeat(visible_width(super::with_bullets("{1}").as_str()) + 9);
        assert_eq!(
            rows[..5],
            [
                super::with_bullets("{1} TODO [#A] Alpha bravo"),
                format!("{indent}charlie delta echo"),
                format!("{indent}foxtrot golf hotel"),
                format!("{indent}:one:two:"),
                String::from("  body"),
            ],
            "{rows:?}"
        );
        assert_eq!(
            view.source_lines[..6],
            [Some(1), Some(1), Some(1), Some(1), Some(2), Some(3)]
        );
        assert!(view.row_contains_line(3, 1));
        assert_eq!(view.row_for_line(1), Some(0));
        assert_eq!(view.headings[1].row, 5);
    }

    #[test]
    fn a_heading_word_wider_than_a_row_breaks_at_the_edge() {
        let path = "/tmp/very/deeply/nested/directory/with/long/names/file.org";
        let source = format!("* INFO T Opened [[file:{path}][{path}]]\nbody\n");
        let (view, rows) = plain_rows(&source, 30);
        assert!(rows.len() > 3, "{rows:?}");
        assert!(rows.iter().all(|row| visible_width(row) <= 30), "{rows:?}");
        let joined: String = rows[..rows.len() - 1]
            .iter()
            .map(|row| row.trim())
            .collect::<Vec<_>>()
            .join("");
        assert!(joined.contains(&path.replace(' ', "")), "{joined}");
        assert!(rows[1].starts_with("  "), "{rows:?}");
        assert_eq!(view.source_lines[rows.len() - 2], Some(1));
        assert_eq!(view.source_lines[rows.len() - 1], Some(2));
    }

    #[test]
    fn a_heading_of_wide_glyphs_wraps_by_display_width_not_bytes() {
        // Each glyph is 3 bytes and 2 columns: 8 glyphs after the bullet
        // and space are 16 columns and 24 bytes.
        let fits = "* 日本語日本語日本\n";
        let (_, rows) = plain_rows(fits, 20);
        assert_eq!(rows.len(), 1, "{rows:?}");
        let source = "* 日本語日本語日本語日本語\n";
        let (view, rows) = plain_rows(source, 20);
        assert!(rows.len() > 1, "{rows:?}");
        assert!(rows.iter().all(|row| visible_width(row) <= 20), "{rows:?}");
        assert!(view
            .source_lines
            .iter()
            .take(rows.len())
            .all(|line| *line == Some(1)));
        assert!(fits.len() > 20 + 1);
    }

    #[test]
    fn the_ascii_pass_counts_columns_and_leaves_other_text_to_the_full_measure() {
        let colored = "\x1b[1;4mab\x1b[0m cd \x1b[38;2;1;2;3mef\x1b[0m";
        assert_eq!(super::ascii_sgr_width(colored.as_bytes()), Some(8));
        assert_eq!(visible_width(colored), 8);
        for other in ["a\tb", "日本", "\x1b]0;x\x07", "ab\x1b[1", "a\x1b"] {
            assert_eq!(super::ascii_sgr_width(other.as_bytes()), None, "{other:?}");
        }
        assert_eq!(visible_width("ab\x1b[1"), 2);
    }

    #[test]
    fn a_heading_that_fits_is_not_rewrapped() {
        let (_, rows) = plain_rows("* TODO Short  :t:\n", 54);
        assert_eq!(rows[0], super::with_bullets("{1} TODO Short  :t:"));
    }
}

#[cfg(test)]
mod source_foreground_tests {
    use super::*;
    use crate::document::{OutlineDocument, Projection};
    use crate::mode::{SourceFace, ORG_MODE};

    fn annotated_document() -> OutlineDocument {
        let source = "* Before\nplain\n* Plot\n#+begin_example\na界e\u{301}⠿abcdefghijklmnopqrstuvxyz\n#+end_example\n";
        let start = source.find("a界").unwrap();
        let end = source[start..].find('\n').unwrap() + start;
        let mut projection = Projection::generated(source.into(), Vec::new());
        projection.appearance.push(SourceFace {
            background: Some(faces::ORG_BLOCK),
            start,
            end,
            face: faces::LINK,
        });
        OutlineDocument::from_projection(&ORG_MODE, projection).unwrap()
    }

    fn render(
        document: &OutlineDocument,
        base: usize,
        width: usize,
        folds: &Folds,
    ) -> RenderOutput {
        let mut output = RenderOutput::default();
        let mut renderer = PositionRenderer::default();
        renderer.set_conversion_facts(document.conversion_facts(), base);
        renderer.render(
            &RenderInput {
                source: document,
                width,
                color: true,
                folded: folds,
                show_drawers: true,
                highlight_source_blocks: false,
                layout: ParagraphLayout::for_mode(&ORG_MODE),
                literals: document.literals().view(0..document.len()),
                todo: Some(document.todo_keywords()),
            },
            &mut output,
        );
        output.bind_positions(document, base);
        output.index_rows();
        output.prepare_source_appearance(document, base);
        output
    }

    #[test]
    fn action_hover_uses_copied_unicode_columns_and_rejects_padding_and_stale_rows() {
        use crate::document::actions::{ActionDocument, ActionId, ActionProvider, SourceAction};
        struct Producer;
        impl ActionProvider for Producer {
            fn prepare(
                &self,
                _: ActionId,
                _: &crate::worker::WorkerPermit,
            ) -> Result<ActionDocument, String> {
                unreachable!()
            }
        }
        let text = "#+begin_example\na界e\u{301}⠿abcdef\n#+end_example\n";
        let start = text.find("a界").unwrap();
        let end = text[start..].find('\n').unwrap() + start;
        let mut projection = Projection::plain(text.into());
        projection.actions.spans.push(SourceAction {
            start,
            end,
            id: ActionId(1),
            hover: true,
        });
        projection.actions.provider = Some(std::sync::Arc::new(Producer));
        let document = OutlineDocument::from_projection(&ORG_MODE, projection).unwrap();
        let mut output = render(&document, 0, 54, &Folds::new());
        let row = output
            .plain_rows()
            .position(|row| row.contains("a界"))
            .unwrap();
        let line = output.plain_rows().nth(row).unwrap();
        let left = UnicodeWidthStr::width(&line[..line.find("a界").unwrap()]);
        let right = left + UnicodeWidthStr::width(&text[start..end]);
        assert_eq!(output.action_hover_at(row, left), Some((left, right)));
        assert_eq!(output.action_hover_at(row, left + 2), Some((left, right)));
        assert_eq!(output.action_hover_at(row, right), None);
        if left > 0 {
            assert_eq!(output.action_hover_at(row, left - 1), None);
        }
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for column in 0..100 {
                std::hint::black_box(output.action_hover_at(row, column));
            }
        });
        assert_eq!(allocations, 0);
        let other = OutlineDocument::org("plain\n");
        output.prepare_source_appearance(&other, 0);
        assert_eq!(output.action_hover_at(row, left), None);
    }

    #[test]
    fn copied_appearance_follows_wrapping_and_sections_without_coloring_chrome() {
        let document = annotated_document();
        for width in [14, 54, 100] {
            let mut output = render(&document, 0, width, &Folds::new());
            let before = output.text.clone();
            let provenance = output.provenance.clone();
            let mut painted = String::new();
            for row in 0..output.row_count() {
                let plain: Vec<_> = output.plain_row(row).chars().collect();
                for face in output.row_faces(row) {
                    assert_eq!(face.background, Some(faces::ORG_BLOCK));
                    painted.extend(&plain[face.start..face.end]);
                }
            }
            assert_eq!(painted, "a界e\u{301}⠿abcdefghijklmnopqrstuvxyz");
            assert_eq!(output.text, before);
            assert_eq!(output.provenance, provenance);
            let start = document.find("* Plot").unwrap();
            let section = document.section(start..document.len());
            let section_output = render(&section, start, width, &Folds::new());
            assert!(!section_output.row_face_spans.is_empty());
            // A different preparation cannot reuse otherwise identical ranges.
            let other = annotated_document();
            output.prepare_source_appearance(&other, 0);
            assert!(output.row_faces(0).is_empty());
            assert!(output.row_face_spans.is_empty());
        }
    }

    #[test]
    fn hidden_folds_and_reindex_never_reuse_old_appearance() {
        let document = annotated_document();
        let mut output = render(&document, 0, 54, &Folds::new());
        assert!(!output.row_face_spans.is_empty());
        output.index_rows();
        assert!(output.row_face_spans.is_empty());
        let mut folded = Folds::new();
        folded.set(document.find("* Plot").unwrap(), Some(Fold::Subtree));
        let output = render(&document, 0, 54, &folded);
        assert!(output.row_face_spans.is_empty());
    }

    #[test]
    fn warm_source_annotation_mapping_and_queries_allocate_nothing() {
        let document = annotated_document();
        let mut output = render(&document, 0, 14, &Folds::new());
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                output.index_rows();
                output.prepare_source_appearance(&document, 0);
                for row in 0..output.row_count() {
                    for face in output.row_faces(row) {
                        assert!(face.start < face.end);
                    }
                }
            }
        });
        assert_eq!(allocations, 0);
    }
}
