//! Approximate rows from a window parse, coloured by a mode's generated
//! tree-sitter highlight matcher.
//!
//! A row far below the exact syntect parse is first coloured from a parse of
//! a window of lines around it (see [`partial`]): the window starts at an
//! item line above the rows and grows while the parse has an error before
//! their end, which is the sign that it opened inside a construct. The
//! matcher's captures map to TextMate scopes, styled by the active syntax
//! theme ([`Palette`]), and rows are written through the same per-line
//! regions as syntect's, so the exact rows that replace them later use the
//! same writers.

use std::ops::Range;

use syntect::{
    highlighting::{Color, FontStyle, Highlighter, Style, Theme},
    parsing::Scope,
};
use tree_sitter::{Node, Parser, Tree};

use crate::ts_highlight::TreeSitterColour;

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

/// The TextMate scope standing for a capture name, trying the full name
/// then each shorter dotted prefix. Capture names are a convention shared by
/// the grammars' highlight queries, so one map serves every language.
pub(super) fn scope_for(capture: &str) -> Option<&'static str> {
    let mut name = capture;
    loop {
        let scope = match name {
            "keyword.storage" => Some("storage.type"),
            "keyword.modifier" => Some("storage.modifier"),
            "keyword" => Some("keyword.control"),
            "function.definition" => Some("entity.name.function"),
            "function.macro" => Some("support.macro"),
            "function.method" => Some("support.function"),
            "function" => Some("support.function"),
            "type.definition" => Some("entity.name.type"),
            "type.builtin" => Some("storage.type"),
            "type" => Some("entity.name.type"),
            "constructor" => Some("entity.name.type"),
            "property" => Some("variable.other.member"),
            "variable.parameter" => Some("variable.parameter"),
            "variable.builtin" => Some("variable.language"),
            "variable" => None,
            "label" => Some("storage.modifier.lifetime"),
            "comment.documentation" => Some("comment.block.documentation"),
            "comment" => Some("comment.line"),
            "string" => Some("string.quoted.double"),
            "escape" => Some("constant.character.escape"),
            "constant.builtin" => Some("constant.language"),
            "constant" => Some("constant.other"),
            "number" => Some("constant.numeric"),
            "attribute" => Some("meta.annotation"),
            "operator" => Some("keyword.operator"),
            "punctuation.bracket" | "punctuation.delimiter" => None,
            "embedded" => None,
            "tag" => Some("entity.name.tag"),
            _ => None,
        };
        if scope.is_some() {
            return scope;
        }
        name = &name[..name.rfind('.')?];
    }
}

/// The paint of one source byte: the length of the capturing node, its
/// pattern, and its capture index plus one (zero is plain text).
pub(super) type Paint = (u32, u32, u16);

/// The style of each capture of one highlight query, by capture index, in
/// one syntax theme, and the row writer shared by every way of finding
/// captures (the generated matcher here, a compiled `Query` in tests).
pub(super) struct Palette {
    styles: Vec<Option<Style>>,
    plain: Style,
}

impl Palette {
    pub(super) fn new(names: &[&str], theme: &Theme) -> Self {
        let highlighter = Highlighter::new(theme);
        let styles = names
            .iter()
            .map(|name| {
                scope_for(name).map(|scope| {
                    highlighter.style_for_stack(&[Scope::new(scope).expect("scope parses")])
                })
            })
            .collect();
        let plain = Style {
            foreground: theme.settings.foreground.unwrap_or(Color::BLACK),
            background: theme.settings.background.unwrap_or(Color::WHITE),
            font_style: FontStyle::empty(),
        };
        Self { styles, plain }
    }

    /// Calls `each` with every line of `lines` of `source`, its styled
    /// regions and whether it is too long to colour, the way syntect's row
    /// loop does: line 0 loses a byte order mark, a line over
    /// [`super::LONG_LINE`] is one plain region, and a line that is not
    /// UTF-8 is one plain region of its lossy text. Styles come from the
    /// captures `feed` reports as (node byte range, pattern index, capture
    /// index), whose offsets are `base` bytes into `source` (a parse of a
    /// window) or zero (a whole parse). The innermost capture wins, and for
    /// one node the earliest pattern. `paint` is reused storage.
    #[allow(clippy::too_many_arguments)] // The writer's inputs are independent.
    pub(super) fn write_rows(
        &self,
        source: &[u8],
        base: usize,
        starts: &[usize],
        lines: Range<usize>,
        paint: &mut Vec<Paint>,
        feed: impl FnOnce(Range<usize>, &mut dyn FnMut(Range<usize>, u32, u32)),
        mut each: impl FnMut(&str, &[(Style, &str)], bool),
    ) {
        if lines.is_empty() {
            return;
        }
        let first = starts[lines.start];
        let last = starts.get(lines.end).copied().unwrap_or(source.len());
        paint.clear();
        paint.resize(last - first, (u32::MAX, u32::MAX, 0));
        feed(
            first.saturating_sub(base)..last - base,
            &mut |node, pattern, capture| {
                if self.styles[capture as usize].is_none() {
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
        let mut regions: Vec<(Style, &str)> = Vec::new();
        for line in lines {
            let start = starts[line];
            let end = starts.get(line + 1).copied().unwrap_or(source.len());
            let mut text_at = start;
            if line == 0 && source[start..end].starts_with("\u{feff}".as_bytes()) {
                text_at += 3;
            }
            let bytes = &source[text_at..end];
            match std::str::from_utf8(bytes) {
                Ok(text) if text.len() <= super::LONG_LINE => {
                    let paint = &paint[text_at - first..end - first];
                    regions.clear();
                    let mut run = 0;
                    for at in 1..=text.len() {
                        if at == text.len() || paint[at].2 != paint[run].2 {
                            let id = paint[run].2;
                            let style = match id {
                                0 => self.plain,
                                id => self.styles[id as usize - 1].unwrap_or(self.plain),
                            };
                            regions.push((style, &text[run..at]));
                            run = at;
                        }
                    }
                    each(text, &regions, false);
                }
                Ok(text) => each(text, &[(self.plain, text)], true),
                Err(_) => {
                    let text = String::from_utf8_lossy(bytes);
                    each(&text, &[(self.plain, &text)], text.len() > super::LONG_LINE);
                }
            }
        }
    }

    /// Bat-format rows for `lines`, as [`Self::write_rows`] writes them.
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
        self.write_rows(
            source,
            base,
            starts,
            lines,
            &mut Vec::new(),
            feed,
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

/// Approximate rows from window parses for one source, owned by its
/// highlighter: the mode's grammar and matcher, the capture styles of the
/// current theme, a reused parser and paint buffer, and the last window,
/// which also serves the next rows it covers.
pub(super) struct TreeColourer {
    colour: &'static TreeSitterColour,
    palette: Palette,
    parser: Option<Parser>,
    paint: Vec<Paint>,
    window: Option<Window>,
    /// Window parses so far, for tests.
    #[cfg(test)]
    pub(super) parses: usize,
}

impl TreeColourer {
    pub(super) fn new(colour: &'static TreeSitterColour, theme: &Theme) -> Self {
        Self {
            colour,
            palette: Palette::new(colour.capture_names, theme),
            parser: None,
            paint: Vec::new(),
            window: None,
            #[cfg(test)]
            parses: 0,
        }
    }

    /// Colours from `theme` from now on; the last window stays parsed.
    pub(super) fn retheme(&mut self, theme: &Theme) {
        self.palette = Palette::new(self.colour.capture_names, theme);
    }

    /// Drops the last window's tree once exact rows are being made.
    pub(super) fn release_window(&mut self) {
        self.window = None;
    }

    /// Calls `each` for every line of `lines` (see [`Palette::write_rows`]),
    /// coloured from a window parse, and returns true; or returns false
    /// without calling it when no window can be parsed.
    pub(super) fn rows(
        &mut self,
        source: &[u8],
        starts: &[usize],
        lines: Range<usize>,
        each: impl FnMut(&str, &[(Style, &str)], bool),
    ) -> bool {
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
                lines.start,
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
        self.palette.write_rows(
            source,
            window.base,
            starts,
            lines,
            &mut self.paint,
            |range, emit| {
                colour.captures(window.tree.root_node(), text, range, &mut |node, p, c| {
                    emit(node.byte_range(), p, c)
                })
            },
            each,
        );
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
