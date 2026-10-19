//! Rows coloured by a mode's generated tree-sitter highlight matcher.
//!
//! The matcher's captures paint the source bytes ([`paint`]): each byte
//! takes its innermost capture, the earliest pattern for one node. Painted
//! lines become [`CaptureRun`]s keyed by capture index, so they hold no
//! colour, and [`Palette::write_runs`] writes rows from them through the
//! same per-line regions as syntect's rows. A capture's colour is its face
//! (`syntax-keyword` and the rest, see [`CAPTURES`]) over the active syntax
//! theme's colour for its TextMate scope ([`Palette`]), so a theme or face
//! change restyles runs without parsing again.
//!
//! The runs come from one of two trees. [`ColourRuns::build`] runs the
//! matcher once over a parse of the whole source and keeps the runs of every
//! chunk; the tree is dropped after. Until that lands, or for a source too
//! large to parse whole, rows come from a parse of a window of lines around
//! them ([`partial`]): the window starts at an item line above the rows and
//! grows while the parse has an error before their end, which is the sign
//! that it opened inside a construct.

use std::ops::Range;

use ov_render::Face;
use syntect::{
    highlighting::{Color, FontStyle, Highlighter, Style, Theme},
    parsing::Scope,
};
use tree_sitter::{Node, Parser, Tree};

use crate::ts_highlight::TreeSitterColour;
use crate::tui::faces::{self, FaceAttributes, FaceId, SyntaxFaces};

#[cfg(test)]
pub(super) mod oracle;

/// Lines a window starts within above its rows before it grows.
pub(super) const LOOKBACK: usize = super::APPROXIMATE_CONTEXT;
/// Lines a window may read below its rows to close the item they end in.
const LOOKAHEAD: usize = 1024;
/// The furthest a growing window looks back.
const MAX_LOOKBACK: usize = 8192;
/// The most source bytes one window parses; a larger window is not parsed
/// (the syntax's own approximate rows stand) or stops growing.
const MAX_WINDOW_BYTES: usize = 1 << 20;

/// A capture that colours text: its name (a dotted family; capture names
/// are a convention the grammars' highlight queries share, so one table
/// serves every language), its face, and the TextMate scope whose colour in
/// the syntax theme is the face's default.
pub(super) struct Capture {
    key: &'static str,
    face: FaceId,
    scope: &'static str,
}

const fn capture(key: &'static str, face: FaceId, scope: &'static str) -> Capture {
    Capture { key, face, scope }
}

/// Every capture that colours text. A capture name not here takes the
/// entry of its longest dotted prefix that is; one with none (variables,
/// punctuation) paints nothing, so an enclosing capture shows through.
pub(super) const CAPTURES: &[Capture] = &[
    capture("keyword", faces::SYNTAX_KEYWORD, "keyword.control"),
    capture(
        "keyword.storage",
        faces::SYNTAX_KEYWORD_STORAGE,
        "storage.type",
    ),
    capture(
        "keyword.modifier",
        faces::SYNTAX_KEYWORD_MODIFIER,
        "storage.modifier",
    ),
    capture("function", faces::SYNTAX_FUNCTION, "support.function"),
    capture(
        "function.definition",
        faces::SYNTAX_FUNCTION_DEFINITION,
        "entity.name.function",
    ),
    capture(
        "function.method",
        faces::SYNTAX_FUNCTION_METHOD,
        "support.function",
    ),
    capture(
        "function.macro",
        faces::SYNTAX_FUNCTION_MACRO,
        "support.macro",
    ),
    capture("type", faces::SYNTAX_TYPE, "entity.name.type"),
    capture(
        "type.definition",
        faces::SYNTAX_TYPE_DEFINITION,
        "entity.name.type",
    ),
    capture("type.builtin", faces::SYNTAX_TYPE_BUILTIN, "storage.type"),
    capture("constructor", faces::SYNTAX_CONSTRUCTOR, "entity.name.type"),
    capture("property", faces::SYNTAX_PROPERTY, "variable.other.member"),
    capture(
        "variable.parameter",
        faces::SYNTAX_VARIABLE_PARAMETER,
        "variable.parameter",
    ),
    capture(
        "variable.builtin",
        faces::SYNTAX_VARIABLE_BUILTIN,
        "variable.language",
    ),
    capture("label", faces::SYNTAX_LABEL, "storage.modifier.lifetime"),
    capture("comment", faces::SYNTAX_COMMENT, "comment.line"),
    capture(
        "comment.documentation",
        faces::SYNTAX_COMMENT_DOCUMENTATION,
        "comment.block.documentation",
    ),
    capture("string", faces::SYNTAX_STRING, "string.quoted.double"),
    capture("escape", faces::SYNTAX_ESCAPE, "constant.character.escape"),
    capture("constant", faces::SYNTAX_CONSTANT, "constant.other"),
    capture(
        "constant.builtin",
        faces::SYNTAX_CONSTANT_BUILTIN,
        "constant.language",
    ),
    capture("number", faces::SYNTAX_NUMBER, "constant.numeric"),
    capture("attribute", faces::SYNTAX_ATTRIBUTE, "meta.annotation"),
    capture("operator", faces::SYNTAX_OPERATOR, "keyword.operator"),
    capture("tag", faces::SYNTAX_TAG, "entity.name.tag"),
];

fn find(name: &str) -> Option<&'static Capture> {
    CAPTURES.iter().find(|capture| capture.key == name)
}

/// The entry of capture `name`: its own, else its longest dotted prefix's.
fn entry(name: &str) -> Option<&'static Capture> {
    let mut name = name;
    loop {
        if let Some(found) = find(name) {
            return Some(found);
        }
        name = &name[..name.rfind('.')?];
    }
}

/// The TextMate scope standing for a capture name.
#[cfg(test)]
pub(super) fn scope_for(capture: &str) -> Option<&'static str> {
    entry(capture).map(|capture| capture.scope)
}

/// Which captures of a query paint, by capture index: those with an entry.
fn paints(names: &[&str]) -> Vec<bool> {
    names.iter().map(|name| entry(name).is_some()).collect()
}

/// `attributes` of a syntax face over `style`: the foreground and the bold,
/// italic and underline bits (the attributes source rows draw).
fn over_style(attributes: FaceAttributes, style: &mut Style) {
    if let Some(fg) = attributes.fg {
        style.foreground = match fg {
            Some([r, g, b]) => Color { r, g, b, a: 255 },
            // bat's mark for the terminal's own colour.
            None => Color {
                r: 0,
                g: 0,
                b: 0,
                a: 1,
            },
        };
    }
    for (bit, font) in [
        (Face::BOLD, FontStyle::BOLD),
        (Face::ITALIC, FontStyle::ITALIC),
        (Face::UNDERLINE, FontStyle::UNDERLINE),
    ] {
        if attributes.attrs_mask & bit != 0 {
            style.font_style.set(font, attributes.attrs & bit != 0);
        }
    }
}

/// The paint of one source byte: the length of the capturing node, its
/// pattern, and its capture index plus one (zero is plain text).
pub(super) type Paint = (u32, u32, u16);

/// Paints the bytes `first..last` of a source into `paint` (reused, one
/// slot per byte) with the captures `feed` reports as (node byte range,
/// pattern index, capture index), whose offsets are `base` bytes into the
/// source (a parse of a window) or zero (a whole parse). Only captures
/// `paints` marks paint; the innermost wins, and for one node the earliest
/// pattern.
fn paint_bytes(
    paints: &[bool],
    paint: &mut Vec<Paint>,
    first: usize,
    last: usize,
    base: usize,
    feed: impl FnOnce(Range<usize>, &mut dyn FnMut(Range<usize>, u32, u32)),
) {
    paint.clear();
    paint.resize(last - first, (u32::MAX, u32::MAX, 0));
    feed(
        first.saturating_sub(base)..last - base,
        &mut |node, pattern, capture| {
            if !paints[capture as usize] {
                return;
            }
            let length = (node.end - node.start) as u32;
            let start = (node.start + base).max(first) - first;
            let end = (node.end + base).min(last).saturating_sub(first);
            for slot in paint.get_mut(start..end).unwrap_or_default() {
                if (length, pattern) < (slot.0, slot.1) {
                    *slot = (length, pattern, capture as u16 + 1);
                }
            }
        },
    );
}

/// The text of `line` as syntect's row loop sees it: the bytes from
/// `.0` (after a byte order mark on line 0) to `.1`, and whether it is
/// coloured at all (UTF-8 and at most [`super::LONG_LINE`] bytes).
fn line_text(source: &[u8], starts: &[usize], line: usize) -> (usize, usize, bool) {
    let start = starts[line];
    let end = starts.get(line + 1).copied().unwrap_or(source.len());
    let mut text_at = start;
    if line == 0 && source[start..end].starts_with("\u{feff}".as_bytes()) {
        text_at += 3;
    }
    let bytes = &source[text_at..end];
    let coloured = bytes.len() <= super::LONG_LINE && std::str::from_utf8(bytes).is_ok();
    (text_at, end, coloured)
}

/// Bytes of one line painted by one capture. Runs of a line are in order
/// and never cross a line end; plain bytes have none. A coloured line is
/// at most [`super::LONG_LINE`] bytes, so a run's length fits.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct CaptureRun {
    /// Its first byte, as an offset into the source.
    start: u32,
    len: u16,
    /// The capture index.
    capture: u16,
}

const _: () = assert!(std::mem::size_of::<CaptureRun>() == 8);
const _: () = assert!(super::LONG_LINE <= u16::MAX as usize);

/// Appends to `runs` the runs of `lines`, whose bytes from `first` on are
/// painted in `paint`.
fn runs_of(
    source: &[u8],
    starts: &[usize],
    lines: Range<usize>,
    paint: &[Paint],
    first: usize,
    runs: &mut Vec<CaptureRun>,
) {
    for line in lines {
        let (text_at, end, coloured) = line_text(source, starts, line);
        if !coloured {
            continue;
        }
        let paint = &paint[text_at - first..end - first];
        let mut run = 0;
        for at in 1..=paint.len() {
            if at == paint.len() || paint[at].2 != paint[run].2 {
                if paint[run].2 != 0 {
                    runs.push(CaptureRun {
                        start: (text_at + run) as u32,
                        len: (at - run) as u16,
                        capture: paint[run].2 - 1,
                    });
                }
                run = at;
            }
        }
    }
}

/// The capture runs of every chunk of one source, from a parse of the whole
/// of it: one arena of runs and the first run of each chunk.
pub(in crate::tui::source_view) struct ColourRuns {
    runs: Vec<CaptureRun>,
    /// `chunks[c]..chunks[c + 1]` are chunk `c`'s runs.
    chunks: Vec<u32>,
}

impl ColourRuns {
    /// The runs of `source` from `colour`'s matcher over `tree`, its whole
    /// parse, a chunk of `chunk_lines` lines at a time; None once
    /// `cancelled` says so, which it is asked before each chunk.
    pub(super) fn build(
        colour: &TreeSitterColour,
        tree: &Tree,
        source: &[u8],
        starts: &[usize],
        chunk_lines: usize,
        cancelled: &mut dyn FnMut() -> bool,
    ) -> Option<Self> {
        let paints = paints(colour.capture_names);
        let count = starts.len().div_ceil(chunk_lines);
        let mut paint = Vec::new();
        let mut runs = Vec::new();
        let mut chunks = Vec::with_capacity(count + 1);
        chunks.push(0);
        let root = tree.root_node();
        for chunk in 0..count {
            if cancelled() {
                return None;
            }
            let lines = chunk * chunk_lines..((chunk + 1) * chunk_lines).min(starts.len());
            let first = starts[lines.start];
            let last = starts.get(lines.end).copied().unwrap_or(source.len());
            paint_bytes(&paints, &mut paint, first, last, 0, |range, emit| {
                colour.captures(root, source, range, &mut |node, pattern, capture| {
                    emit(node.byte_range(), pattern, capture)
                })
            });
            runs_of(source, starts, lines, &paint, first, &mut runs);
            chunks.push(u32::try_from(runs.len()).ok()?);
        }
        runs.shrink_to_fit();
        Some(Self { runs, chunks })
    }

    /// The runs of chunk `chunk`.
    pub(super) fn chunk(&self, chunk: usize) -> &[CaptureRun] {
        match (self.chunks.get(chunk), self.chunks.get(chunk + 1)) {
            (Some(&first), Some(&end)) => &self.runs[first as usize..end as usize],
            _ => &[],
        }
    }

    /// The bytes the runs hold.
    #[cfg(test)]
    pub(in crate::tui::source_view) fn heap_bytes(&self) -> usize {
        self.runs.capacity() * std::mem::size_of::<CaptureRun>()
            + self.chunks.capacity() * std::mem::size_of::<u32>()
    }
}

/// The style of each capture of one highlight query, by capture index, in
/// one syntax theme and set of syntax faces, and the row writer shared by
/// every way of finding captures (the generated matcher here, a compiled
/// `Query` in tests).
pub(super) struct Palette {
    /// None for a capture that paints nothing.
    styles: Vec<Option<Style>>,
    paints: Vec<bool>,
    plain: Style,
}

impl Palette {
    /// A capture's style is its scope's in `theme`, then the attributes
    /// `faces` sets of each face from its family's down to its own (for
    /// `keyword.storage`: `syntax-keyword`, then `syntax-keyword-storage`).
    pub(super) fn new(names: &[&str], theme: &Theme, faces: SyntaxFaces) -> Self {
        let highlighter = Highlighter::new(theme);
        let styles = names
            .iter()
            .map(|name| {
                let found = entry(name)?;
                let mut style =
                    highlighter.style_for_stack(&[Scope::new(found.scope).expect("scope parses")]);
                let family = found
                    .key
                    .match_indices('.')
                    .map(|(at, _)| at)
                    .chain([found.key.len()]);
                for at in family {
                    if let Some(attributes) =
                        find(&found.key[..at]).and_then(|face| faces.get(face.face))
                    {
                        over_style(attributes, &mut style);
                    }
                }
                Some(style)
            })
            .collect();
        let plain = Style {
            foreground: theme.settings.foreground.unwrap_or(Color::BLACK),
            background: theme.settings.background.unwrap_or(Color::WHITE),
            font_style: FontStyle::empty(),
        };
        Self {
            styles,
            paints: paints(names),
            plain,
        }
    }

    /// Calls `each` with every line of `lines` of `source`, its styled
    /// regions and whether it is too long to colour, the way syntect's row
    /// loop does: line 0 loses a byte order mark, a line over
    /// [`super::LONG_LINE`] is one plain region, and a line that is not
    /// UTF-8 is one plain region of its lossy text. Styles come from `runs`,
    /// which hold at least the runs of `lines`, in order; `regions` is
    /// reused storage.
    pub(super) fn write_runs<'s>(
        &self,
        source: &'s [u8],
        starts: &[usize],
        lines: Range<usize>,
        runs: &[CaptureRun],
        regions: &mut Vec<(Style, &'s str)>,
        mut each: impl FnMut(&str, &[(Style, &str)], bool),
    ) {
        let Some(&from) = starts.get(lines.start) else {
            return;
        };
        let mut next = runs.partition_point(|run| (run.start as usize) < from);
        for line in lines {
            let (text_at, end, coloured) = line_text(source, starts, line);
            let bytes = &source[text_at..end];
            if !coloured {
                match std::str::from_utf8(bytes) {
                    Ok(text) => each(text, &[(self.plain, text)], true),
                    Err(_) => {
                        let text = String::from_utf8_lossy(bytes);
                        each(&text, &[(self.plain, &text)], text.len() > super::LONG_LINE);
                    }
                }
                continue;
            }
            let text = std::str::from_utf8(bytes).unwrap_or_default();
            regions.clear();
            let mut at = 0;
            while let Some(run) = runs.get(next).filter(|run| (run.start as usize) < end) {
                next += 1;
                let start = run.start as usize - text_at;
                let stop = start + run.len as usize;
                if at < start {
                    regions.push((self.plain, &text[at..start]));
                }
                let style = self.styles[run.capture as usize].unwrap_or(self.plain);
                regions.push((style, &text[start..stop]));
                at = stop;
            }
            if at < text.len() {
                regions.push((self.plain, &text[at..]));
            }
            each(text, regions, false);
        }
    }

    /// Bat-format rows for `lines`, painted as [`paint_bytes`] paints them
    /// from `feed` (offsets `base` bytes into `source`).
    #[cfg(test)]
    pub(super) fn rows(
        &self,
        source: &[u8],
        base: usize,
        starts: &[usize],
        lines: Range<usize>,
        feed: impl FnOnce(Range<usize>, &mut dyn FnMut(Range<usize>, u32, u32)),
    ) -> Vec<String> {
        let mut rows = Vec::with_capacity(lines.len());
        if lines.is_empty() {
            return rows;
        }
        let first = starts[lines.start];
        let last = starts.get(lines.end).copied().unwrap_or(source.len());
        let mut paint = Vec::new();
        paint_bytes(&self.paints, &mut paint, first, last, base, feed);
        let mut runs = Vec::new();
        runs_of(source, starts, lines.clone(), &paint, first, &mut runs);
        self.write_runs(
            source,
            starts,
            lines,
            &runs,
            &mut Vec::new(),
            |_, regions, _| rows.push(super::bat_row(regions)),
        );
        rows
    }
}

fn indent(line: &[u8]) -> usize {
    line.iter()
        .take_while(|byte| matches!(**byte, b' ' | b'\t'))
        .count()
}

fn line_bytes<'s>(source: &'s [u8], starts: &[usize], line: usize) -> &'s [u8] {
    let end = starts.get(line + 1).copied().unwrap_or(source.len());
    &source[starts[line]..end]
}

/// Where a window starts and whether it grows. The viewer uses
/// [`Self::GROW`]; the oracle tests also check the fixed starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct WindowRule {
    /// Start at the nearest line within [`LOOKBACK`] that starts an item
    /// (`source_outline::starts_item`, the outline's piece rule); without an
    /// item, or with `items` off, at the nearest least-indented line there
    /// that does not open with a closing bracket.
    items: bool,
    /// While the window's tree has an error before the end of its rows,
    /// start again from the nearest item at least 256, 512, 1024 ... lines
    /// above them, up to [`MAX_LOOKBACK`] lines: the outline's rule for
    /// refusing a piece cut inside an item.
    grow: bool,
}

impl WindowRule {
    pub(super) const GROW: Self = Self {
        items: true,
        grow: true,
    };
    #[cfg(test)]
    pub(super) const INDENT: Self = Self {
        items: false,
        grow: false,
    };
    #[cfg(test)]
    pub(super) const ITEM: Self = Self {
        items: true,
        grow: false,
    };
}

fn window_start(
    source: &[u8],
    starts: &[usize],
    target: usize,
    rule: WindowRule,
    lookback: usize,
) -> usize {
    let lookback = target.saturating_sub(lookback)..target;
    if rule.items {
        if let Some(line) = lookback
            .clone()
            .rev()
            .find(|line| crate::source_outline::starts_item(source, starts[*line]))
        {
            return line;
        }
    }
    let opens = |line: usize| {
        let bytes = line_bytes(source, starts, line);
        let at = indent(bytes);
        bytes
            .get(at)
            .is_some_and(|byte| !byte.is_ascii_whitespace() && !matches!(byte, b'}' | b')' | b']'))
            .then_some(at)
    };
    lookback
        .clone()
        .filter_map(|line| opens(line).map(|at| (at, std::cmp::Reverse(line))))
        .min()
        .map_or(lookback.start, |(_, line)| line.0)
}

/// The lines a window parse for the rows `start..view_end` reads: from
/// `start` down to the first line at or after `view_end` indented no deeper
/// than `start` that either starts something (exclusive) or is made only of
/// closers (inclusive), at most [`LOOKAHEAD`] lines below the rows. That
/// closes the item the window opened in. Stopping at a fixed line, or at the
/// indentation of the last row, cuts an item open, and error recovery then
/// misplaces errors inside the rows (a cut function header loses its name
/// capture). When the window opened outside an item longer than the
/// lookahead (rows inside a long test module), it ends at the least
/// indented such line instead, closing the item the rows end in: cut at an
/// arbitrary line, recovery can make the whole window one error.
fn window_lines(source: &[u8], starts: &[usize], start: usize, view_end: usize) -> Range<usize> {
    let level = indent(line_bytes(source, starts, start));
    let limit = (view_end + LOOKAHEAD).min(starts.len());
    // The least indented boundary so far: its indentation and the end.
    let mut least: Option<(usize, usize)> = None;
    for line in view_end..limit {
        let bytes = line_bytes(source, starts, line);
        let at = indent(bytes);
        let Some(first) = bytes.get(at).filter(|byte| !byte.is_ascii_whitespace()) else {
            continue;
        };
        if least.is_some_and(|(indent, _)| indent <= at) {
            continue;
        }
        // A line of closers ends the item; a line such as `) -> T {` that
        // only starts with one continues it.
        let closes = bytes[at..].iter().all(|byte| {
            matches!(
                byte,
                b'}' | b')' | b']' | b';' | b',' | b' ' | b'\t' | b'\r' | b'\n'
            )
        });
        if closes || !matches!(first, b'}' | b')' | b']') {
            let end = line + usize::from(closes);
            if at <= level {
                return start..end;
            }
            least = Some((at, end));
        }
    }
    start..least.map_or(limit, |(_, end)| end)
}

/// Whether an error or missing node starts before byte `limit`, the end of
/// the rows: an error there can come from a window that opened inside a
/// construct, while one below it comes from where the window was cut. An
/// error made only of closing brackets (and separators) is not counted: it
/// is the end of a block the window opened inside, such as a long module,
/// whose rows parse as they do whole, and growing to its start would parse
/// the whole block. `text` is the window's text.
fn error_before(node: Node<'_>, limit: usize, text: &[u8]) -> bool {
    if node.start_byte() >= limit || !node.has_error() {
        return false;
    }
    if node.is_missing() {
        return true;
    }
    if node.is_error() {
        return !text[node.byte_range()].iter().all(|byte| {
            byte.is_ascii_whitespace() || matches!(byte, b'}' | b')' | b']' | b';' | b',')
        });
    }
    let mut walk = node.walk();
    let found = node
        .children(&mut walk)
        .any(|child| error_before(child, limit, text));
    found
}

/// A parse of the lines `lines` alone; node offsets are `base` bytes into
/// the source.
pub(super) struct Window {
    pub(super) tree: Tree,
    pub(super) base: usize,
    pub(super) lines: Range<usize>,
}

/// The window parse for the rows `target..view_end` under `rule`, or None
/// when the parser gives up or the first window is over
/// [`MAX_WINDOW_BYTES`]; growth stops at that size with the last window.
pub(super) fn partial(
    parser: &mut Parser,
    source: &[u8],
    starts: &[usize],
    target: usize,
    view_end: usize,
    rule: WindowRule,
) -> Option<Window> {
    let mut lookback = LOOKBACK;
    let mut start = window_start(source, starts, target, rule, lookback);
    let mut parsed: Option<Window> = None;
    loop {
        let lines = window_lines(source, starts, start, view_end);
        let base = starts[lines.start];
        let end = starts.get(lines.end).copied().unwrap_or(source.len());
        if end - base > MAX_WINDOW_BYTES {
            return parsed;
        }
        let tree = parser.parse(&source[base..end], None)?;
        // Errors past the rows come from where the window was cut.
        let view_byte = starts.get(view_end).copied().unwrap_or(source.len()) - base;
        let done = !rule.grow
            || !error_before(tree.root_node(), view_byte, &source[base..end])
            || start == 0
            || lookback >= MAX_LOOKBACK;
        parsed = Some(Window { tree, base, lines });
        if done {
            return parsed;
        }
        // The window opened inside something: restart at the nearest item
        // at least `lookback` lines above the target, doubling each time.
        let above = target.saturating_sub(lookback);
        start = window_start(source, starts, above + 1, rule, LOOKBACK).min(above);
        lookback *= 2;
    }
}

/// Tree-sitter rows for one source, owned by its highlighter: the mode's
/// grammar and matcher, the capture styles of the current colours, a
/// reused parser, paint and run buffers, and the last window, which also
/// serves the next rows it covers.
pub(super) struct TreeColourer {
    colour: &'static TreeSitterColour,
    palette: Palette,
    parser: Option<Parser>,
    paint: Vec<Paint>,
    runs: Vec<CaptureRun>,
    window: Option<Window>,
    /// Window parses so far, for tests.
    #[cfg(test)]
    pub(super) parses: usize,
}

impl TreeColourer {
    pub(super) fn new(
        colour: &'static TreeSitterColour,
        theme: &Theme,
        faces: SyntaxFaces,
    ) -> Self {
        Self {
            colour,
            palette: Palette::new(colour.capture_names, theme, faces),
            parser: None,
            paint: Vec::new(),
            runs: Vec::new(),
            window: None,
            #[cfg(test)]
            parses: 0,
        }
    }

    /// Colours from `theme` and `faces` from now on; the last window stays
    /// parsed.
    pub(super) fn retheme(&mut self, theme: &Theme, faces: SyntaxFaces) {
        self.palette = Palette::new(self.colour.capture_names, theme, faces);
    }

    #[cfg(test)]
    pub(super) fn window_end(&self) -> usize {
        self.window.as_ref().map_or(0, |window| window.lines.end)
    }

    /// Drops the last window's tree once exact rows are being made.
    pub(super) fn release_window(&mut self) {
        self.window = None;
    }

    /// Calls `each` for every line of chunk `chunk` (lines `lines`), as
    /// [`Palette::write_runs`] does, coloured from `whole`, the runs of a
    /// parse of the whole source.
    pub(super) fn whole_rows(
        &self,
        source: &[u8],
        starts: &[usize],
        whole: &ColourRuns,
        chunk: usize,
        lines: Range<usize>,
        each: impl FnMut(&str, &[(Style, &str)], bool),
    ) {
        self.palette.write_runs(
            source,
            starts,
            lines,
            whole.chunk(chunk),
            &mut Vec::new(),
            each,
        );
    }

    /// Calls `each` for every line of `lines` uncoloured, as
    /// [`Palette::write_runs`] writes a line without runs.
    pub(super) fn plain_rows(
        &self,
        source: &[u8],
        starts: &[usize],
        lines: Range<usize>,
        each: impl FnMut(&str, &[(Style, &str)], bool),
    ) {
        self.palette
            .write_runs(source, starts, lines, &[], &mut Vec::new(), each);
    }

    /// Calls `each` for every line of `lines` (see [`Palette::write_runs`]),
    /// coloured from a window parse, and returns true; or returns false
    /// without calling it when no window can be parsed. With `from_top` the
    /// window starts at the first line of the source, so nothing can be
    /// open above it, and ends where the rows' last item closes.
    pub(super) fn rows(
        &mut self,
        source: &[u8],
        starts: &[usize],
        lines: Range<usize>,
        from_top: bool,
        each: impl FnMut(&str, &[(Style, &str)], bool),
    ) -> bool {
        if lines.is_empty() {
            return true;
        }
        let view_byte = starts.get(lines.end).copied().unwrap_or(source.len());
        let covered = self.window.as_ref().is_some_and(|window| {
            window.lines.start <= lines.start
                && lines.end <= window.lines.end
                && !error_before(
                    window.tree.root_node(),
                    view_byte - window.base,
                    &source[window.base..],
                )
        });
        if !covered {
            self.window = None;
            if self.parser.is_none() {
                let mut parser = Parser::new();
                if parser.set_language(&(self.colour.language)()).is_err() {
                    return false;
                }
                self.parser = Some(parser);
            }
            let Some(parser) = self.parser.as_mut() else {
                return false;
            };
            let Some(window) = partial(
                parser,
                source,
                starts,
                if from_top { 0 } else { lines.start },
                lines.end,
                WindowRule::GROW,
            ) else {
                return false;
            };
            #[cfg(test)]
            {
                self.parses += 1;
            }
            self.window = Some(window);
        }
        let Some(window) = &self.window else {
            return false;
        };
        let colour = self.colour;
        let text = &source[window.base..];
        let first = starts[lines.start];
        paint_bytes(
            &self.palette.paints,
            &mut self.paint,
            first,
            view_byte,
            window.base,
            |range, emit| {
                colour.captures(window.tree.root_node(), text, range, &mut |node, p, c| {
                    emit(node.byte_range(), p, c)
                })
            },
        );
        self.runs.clear();
        runs_of(
            source,
            starts,
            lines.clone(),
            &self.paint,
            first,
            &mut self.runs,
        );
        self.palette
            .write_runs(source, starts, lines, &self.runs, &mut Vec::new(), each);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A module of `items` three-line functions, then a top-level function.
    fn long_module(items: usize) -> (Vec<u8>, Vec<usize>) {
        let mut source = String::from("use std::fmt;\n\nmod tests {\n");
        for item in 0..items {
            source.push_str(&format!(
                "    fn t{item}() {{\n        let x = {item};\n    }}\n"
            ));
        }
        source.push_str("}\n\nfn after() {}\n");
        let source = source.into_bytes();
        let starts = crate::resource::line_starts(&source);
        (source, starts)
    }

    fn rust_parser() -> Parser {
        let mut parser = Parser::new();
        parser
            .set_language(&(crate::mode::RUST_COLOUR.language)())
            .unwrap();
        parser
    }

    #[test]
    fn the_end_of_a_long_module_does_not_grow_the_window() {
        let (source, starts) = long_module(3000);
        let lines = starts.len();
        // The rows hold the module's closing brace: the window opened
        // inside the module, and only that brace is an error.
        let rows = lines - 100..lines;
        let window = partial(
            &mut rust_parser(),
            &source,
            &starts,
            rows.start,
            rows.end,
            WindowRule::GROW,
        )
        .unwrap();
        assert!(window.tree.root_node().has_error());
        assert!(
            window.lines.len() <= LOOKBACK + rows.len(),
            "the window grew to {} lines",
            window.lines.len()
        );
    }

    #[test]
    fn rows_inside_a_long_module_end_the_window_at_an_item() {
        let (source, starts) = long_module(3000);
        let rows = 4000..4128;
        let window = partial(
            &mut rust_parser(),
            &source,
            &starts,
            rows.start,
            rows.end,
            WindowRule::GROW,
        )
        .unwrap();
        // The module does not close within the lookahead, so the window
        // ends after the function the rows end in, and parses cleanly.
        assert!(window.lines.end - rows.end < 4, "{:?}", window.lines);
        let end = starts[window.lines.end] - window.base;
        assert!(!error_before(
            window.tree.root_node(),
            end,
            &source[window.base..]
        ));
        assert!(window.lines.len() <= LOOKBACK + rows.len() + 4);
    }
}
