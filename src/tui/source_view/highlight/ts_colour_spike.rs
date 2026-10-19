//! C631 spike, test-only: tree-sitter colouring measured against syntect.
//!
//! Nothing here is used by the viewer. The ignored tests print measurements:
//!
//! ```sh
//! # every measurement on one file, viewport at line 60,892 (1-based)
//! OV_C631_FILE=~/.cache/org-view/deep-open-timing/huge.rs OV_C631_LINE=60892 \
//!   scripts/guarded-cargo test --release c631_measure -- --ignored --nocapture
//! # one cold first use in this process (run the test binary once per sample)
//! OV_C631_COLD=ts-first ... c631_cold -- --ignored --nocapture
//! # C633: one cold compile of a query variant per process; pattern classes
//! OV_C633_CASE=rest ... c633_compile_cold -- --ignored --nocapture
//! ... c633_classes c633_pattern_costs -- --ignored --nocapture
//! ```
//!
//! Colours come from the syntax theme through TextMate scopes: each capture
//! name of the highlight query maps to one scope, and syntect's theme
//! matcher gives that scope's style, so rows are written by the same
//! `bat_row` writer as the syntect path and can be compared byte for byte.

use std::{
    ops::Range,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use syntect::highlighting::{Color, FontStyle, Highlighter, Style, Theme};
use syntect::parsing::Scope;
use tree_sitter::{
    Language, Parser, Point, Query, QueryCursor, Range as TsRange, StreamingIterator, Tree,
};

use super::{bat_row, Assets};

mod matcher_gen;
// Written by `matcher_gen::c641_generate`; formatted by the generator.
#[rustfmt::skip]
mod matcher_rust;
mod matcher_runtime;

/// Rows in the measured viewport.
const VIEW_ROWS: usize = 30;
/// Lines a partial parse may look back above its target.
const LOOKBACK: usize = 256;
/// Lines a partial parse may read below the viewport to close the item the
/// viewport ends in.
const LOOKAHEAD: usize = 1024;

/// Captures the crate query lumps under `keyword`, split the way bat's Rust
/// grammar splits them, and four fixes: all-caps constants (the crate's
/// pattern has a stray quote and never matches), method calls (the crate's
/// earlier `property` pattern wins over its own `function.method`), closure
/// parameters and comparison and assignment operators. Prepended to the crate query: when two patterns
/// capture the same node, the earlier pattern wins.
const RUST_REFINE: &str = r#"
["fn" "struct" "enum" "trait" "type" "impl" "mod" "let" "const" "static" "union" "macro_rules!"] @keyword.storage
["pub" "unsafe" "extern" "async" "move" "ref" "dyn" "default"] @keyword.modifier
(mutable_specifier) @keyword.modifier
(crate) @keyword.modifier
(self) @variable.builtin
(function_item name: (identifier) @function.definition)
(function_signature_item name: (identifier) @function.definition)
(struct_item name: (type_identifier) @type.definition)
(enum_item name: (type_identifier) @type.definition)
(trait_item name: (type_identifier) @type.definition)
((identifier) @constant (#match? @constant "^[A-Z][A-Z\\d_]+$"))
(call_expression function: (field_expression field: (field_identifier) @function.method))
(closure_parameters (identifier) @variable.parameter)
["=" "==" "!=" "<=" ">=" "&&" "||" "+" "-" "+=" "-=" "=>" "?"] @operator
(unary_expression "!" @operator)
"#;

/// The TextMate scope standing for a capture name, trying the full name
/// then each shorter dotted prefix.
fn scope_for(capture: &str) -> Option<&'static str> {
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

/// The style of each capture of one highlight query, by capture index, and
/// the row writer shared by every way of finding captures (the compiled
/// `Query` here, the C641 generated matcher).
struct Palette {
    styles: Vec<Option<Style>>,
    plain: Style,
}

impl Palette {
    fn new<'n>(names: impl IntoIterator<Item = &'n str>, theme: &Theme) -> Self {
        let highlighter = Highlighter::new(theme);
        let styles = names
            .into_iter()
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

    /// ANSI rows for `lines` of `source` from the captures `feed` reports
    /// as (node byte range, pattern index, capture index), whose offsets are
    /// `base` bytes into `source` (a standalone parse of a window) or zero (a
    /// whole parse, or one with included ranges). Innermost capture wins; for
    /// one node, the earliest pattern wins.
    fn rows(
        &self,
        source: &[u8],
        base: usize,
        starts: &[usize],
        lines: Range<usize>,
        feed: impl FnOnce(Range<usize>, &mut dyn FnMut(Range<usize>, u32, u32)),
    ) -> Vec<String> {
        let first = starts[lines.start];
        let last = starts.get(lines.end).copied().unwrap_or(source.len());
        let span = last - first;
        // (node length, pattern, style + 1) per byte; zero style is plain.
        let mut paint: Vec<(u32, u32, u16)> = vec![(u32::MAX, u32::MAX, 0); span];
        feed(
            first.saturating_sub(base)..last - base,
            &mut |node, pattern, capture| {
                if self.styles[capture as usize].is_none() {
                    return;
                }
                let length = (node.end - node.start) as u32;
                let start = (node.start + base).max(first) - first;
                let end = (node.end + base).min(last).saturating_sub(first);
                for slot in paint.iter_mut().take(end).skip(start) {
                    if (length, pattern) < (slot.0, slot.1) {
                        *slot = (length, pattern, capture as u16 + 1);
                    }
                }
            },
        );
        let mut rows = Vec::with_capacity(lines.len());
        let mut regions: Vec<(Style, &str)> = Vec::new();
        for line in lines {
            let start = starts[line];
            let end = starts.get(line + 1).copied().unwrap_or(source.len());
            let text = std::str::from_utf8(&source[start..end]).expect("UTF-8 fixture");
            regions.clear();
            let mut run = 0;
            for at in 1..=text.len() {
                if at == text.len() || paint[start + at - first].2 != paint[start + run - first].2 {
                    let id = paint[start + run - first].2;
                    let style = if id == 0 {
                        self.plain
                    } else {
                        self.styles[id as usize - 1].unwrap_or(self.plain)
                    };
                    regions.push((style, &text[run..at]));
                    run = at;
                }
            }
            rows.push(bat_row(&regions));
        }
        rows
    }
}

/// One language's compiled highlight query and the style of each capture.
struct Colouring {
    query: Query,
    palette: Palette,
}

impl Colouring {
    fn new(language: &Language, query: &str, theme: &Theme) -> Self {
        let query = Query::new(language, query).expect("highlight query compiles");
        let palette = Palette::new(query.capture_names().iter().copied(), theme);
        Self { query, palette }
    }

    /// ANSI rows for `lines` of `source`, coloured from `tree` by the
    /// compiled query; see [`Palette::rows`] for `base`.
    fn rows(
        &self,
        tree: &Tree,
        source: &[u8],
        base: usize,
        starts: &[usize],
        lines: Range<usize>,
        cursor: &mut QueryCursor,
    ) -> Vec<String> {
        self.palette
            .rows(source, base, starts, lines, |range, emit| {
                cursor.set_byte_range(range);
                let mut captures = cursor.captures(&self.query, tree.root_node(), &source[base..]);
                while let Some((hit, index)) = captures.next() {
                    let capture = hit.captures[*index];
                    emit(
                        capture.node.byte_range(),
                        hit.pattern_index as u32,
                        capture.index,
                    );
                }
            })
    }
}

fn rust_colouring(theme: &Theme, refine: bool) -> Colouring {
    let query = if refine {
        format!("{RUST_REFINE}\n{}", tree_sitter_rust::HIGHLIGHTS_QUERY)
    } else {
        tree_sitter_rust::HIGHLIGHTS_QUERY.to_owned()
    };
    Colouring::new(&tree_sitter_rust::LANGUAGE.into(), &query, theme)
}

fn rust_parser() -> Parser {
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_rust::LANGUAGE.into())
        .expect("Rust grammar loads");
    parser
}

fn indent(line: &[u8]) -> usize {
    line.iter()
        .take_while(|byte| matches!(**byte, b' ' | b'\t'))
        .count()
}

fn line_bytes<'a>(source: &'a [u8], starts: &[usize], line: usize) -> &'a [u8] {
    let end = starts.get(line + 1).copied().unwrap_or(source.len());
    &source[starts[line]..end]
}

/// Where a partial parse for `target` starts.
#[derive(Clone, Copy, Debug)]
enum WindowRule {
    /// The nearest least-indented line in [`LOOKBACK`] lines above that does
    /// not open with a closing bracket (the syntect approximate rule, minus
    /// closers, which would open the parse with an error).
    Indent,
    /// The nearest column-zero line within [`LOOKBACK`] that starts an item
    /// (`source_outline::item_around`'s rule); else [`Self::Indent`].
    Item,
    /// [`Self::Item`], then while the window's tree has an error, again from
    /// the nearest item at least 256, 512, 1024 ... lines above the target,
    /// up to [`MAX_LOOKBACK`] lines: the outline's rule for refusing a piece
    /// cut inside an item.
    Grow,
}

/// The furthest a [`WindowRule::Grow`] window looks back.
const MAX_LOOKBACK: usize = 8192;

fn window_start(
    source: &[u8],
    starts: &[usize],
    target: usize,
    rule: WindowRule,
    lookback: usize,
) -> usize {
    let lookback = target.saturating_sub(lookback)..target;
    let opens = |line: usize| {
        let bytes = line_bytes(source, starts, line);
        let at = indent(bytes);
        bytes
            .get(at)
            .is_some_and(|byte| !byte.is_ascii_whitespace() && !matches!(byte, b'}' | b')' | b']'))
            .then_some(at)
    };
    if !matches!(rule, WindowRule::Indent) {
        if let Some(line) = lookback.clone().rev().find(|line| opens(*line) == Some(0)) {
            return line;
        }
    }
    lookback
        .clone()
        .filter_map(|line| opens(line).map(|at| (at, std::cmp::Reverse(line))))
        .min()
        .map_or(lookback.start, |(_, line)| line.0)
}

/// The lines a partial parse for the viewport `start..view_end` reads: from
/// `start` down to the first line at or after `view_end` indented no deeper
/// than `start` that either starts something (exclusive) or is made only of
/// closers (inclusive), at most [`LOOKAHEAD`] lines below the viewport. That
/// closes the item the window opened in. Stopping at a fixed line, or at the
/// indentation of the viewport's last line, cuts an item open, and error
/// recovery then misplaces errors inside the viewport (a cut function header
/// loses its name capture).
fn window_lines(source: &[u8], starts: &[usize], start: usize, view_end: usize) -> Range<usize> {
    let level = indent(line_bytes(source, starts, start));
    let limit = (view_end + LOOKAHEAD).min(starts.len());
    for line in view_end..limit {
        let bytes = line_bytes(source, starts, line);
        let at = indent(bytes);
        let Some(first) = bytes.get(at).filter(|byte| !byte.is_ascii_whitespace()) else {
            continue;
        };
        if at <= level {
            // A line of closers ends the item; a line such as `) -> T {` that
            // only starts with one continues it.
            let closes = bytes[at..].iter().all(|byte| {
                matches!(
                    byte,
                    b'}' | b')' | b']' | b';' | b',' | b' ' | b'\t' | b'\r' | b'\n'
                )
            });
            if closes || !matches!(first, b'}' | b')' | b']') {
                return start..line + usize::from(closes);
            }
        }
    }
    start..limit
}

/// Lines `window` parsed alone. Returns the tree and its base offset.
fn parse_window(
    parser: &mut Parser,
    source: &[u8],
    starts: &[usize],
    window: Range<usize>,
) -> (Tree, usize) {
    let first = starts[window.start];
    let last = starts.get(window.end).copied().unwrap_or(source.len());
    (
        parser.parse(&source[first..last], None).expect("parse"),
        first,
    )
}

/// The partial parse for the viewport `target..view_end` under `rule`:
/// the tree, its base offset and the window's lines.
fn partial(
    parser: &mut Parser,
    source: &[u8],
    starts: &[usize],
    target: usize,
    view_end: usize,
    rule: WindowRule,
) -> (Tree, usize, Range<usize>) {
    let mut lookback = LOOKBACK;
    let mut start = window_start(source, starts, target, rule, lookback);
    loop {
        let window = window_lines(source, starts, start, view_end);
        let (tree, base) = parse_window(parser, source, starts, window.clone());
        // Errors past the viewport come from where the window was cut.
        let view_byte = starts.get(view_end).copied().unwrap_or(source.len()) - base;
        if !matches!(rule, WindowRule::Grow)
            || !error_before(tree.root_node(), view_byte)
            || start == 0
            || lookback >= MAX_LOOKBACK
        {
            return (tree, base, window);
        }
        // The window opened inside something: restart at the nearest item
        // at least `lookback` lines above the target, doubling each time.
        let above = target.saturating_sub(lookback);
        start = window_start(source, starts, above + 1, rule, LOOKBACK).min(above);
        lookback *= 2;
    }
}

/// Whether an error or missing node starts before byte `limit`, the end of
/// the viewport: an error there can come from a window that opened inside a
/// construct, while one below it comes from where the window was cut.
fn error_before(node: tree_sitter::Node<'_>, limit: usize) -> bool {
    if node.start_byte() >= limit || !node.has_error() {
        return false;
    }
    if node.is_error() || node.is_missing() {
        return true;
    }
    let mut walk = node.walk();
    let found = node
        .children(&mut walk)
        .any(|child| error_before(child, limit));
    found
}

/// The same window as an included range of the whole source, so node
/// offsets are absolute.
fn parse_included(
    parser: &mut Parser,
    source: &[u8],
    starts: &[usize],
    window: Range<usize>,
) -> Tree {
    let first = starts[window.start];
    let last = starts.get(window.end).copied().unwrap_or(source.len());
    let point = |line: usize| Point {
        row: line,
        column: 0,
    };
    let end_point = if window.end < starts.len() {
        point(window.end)
    } else {
        point(starts.len())
    };
    parser
        .set_included_ranges(&[TsRange {
            start_byte: first,
            end_byte: last,
            start_point: point(window.start),
            end_point,
        }])
        .expect("included range");
    let tree = parser.parse(source, None).expect("parse");
    parser.set_included_ranges(&[]).expect("reset ranges");
    tree
}

fn median(mut samples: Vec<Duration>) -> Duration {
    samples.sort();
    samples[samples.len() / 2]
}

fn ms(duration: Duration) -> String {
    format!("{:.3}", duration.as_secs_f64() * 1000.0)
}

fn time<R>(work: impl FnOnce() -> R) -> (R, Duration) {
    let start = Instant::now();
    let result = work();
    (result, start.elapsed())
}

fn reps() -> usize {
    std::env::var("OV_C631_REPS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(7)
}

fn fixture() -> (PathBuf, Vec<u8>, Vec<usize>, usize) {
    let path =
        PathBuf::from(std::env::var("OV_C631_FILE").expect("OV_C631_FILE names a Rust file"));
    let source = std::fs::read(&path).expect("fixture reads");
    let starts = crate::resource::line_starts(&source);
    let target = std::env::var("OV_C631_LINE")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .map_or(0, |line| line.saturating_sub(1))
        .min(starts.len().saturating_sub(VIEW_ROWS));
    (path, source, starts, target)
}

/// Heap bytes in use by the C allocator, which tree-sitter allocates from.
fn c_heap() -> usize {
    // SAFETY: mallinfo2 only reads the allocator's statistics.
    unsafe { libc::mallinfo2() }.uordblks
}

/// Syntect's exact rows for every line, from a fresh highlighter.
fn syntect_all_rows(assets: &Assets, source: &[u8], path: &Path) -> Vec<String> {
    let mut highlighter = assets
        .highlighter(source, path, None, None)
        .expect("highlighter");
    let mut rows = Vec::new();
    for chunk in 0..highlighter.chunk_count() {
        rows.extend(
            highlighter
                .highlight(chunk, true, false)
                .expect("chunk")
                .expect("rows")
                .rows,
        );
    }
    rows
}

/// Syntect's approximate rows for the viewport at `target`, as a far
/// viewport is first coloured today.
fn syntect_approximate(assets: &Assets, source: &[u8], path: &Path, target: usize) -> Vec<String> {
    let mut highlighter = assets
        .highlighter(source, path, None, None)
        .expect("highlighter");
    let chunk = super::super::CHUNK;
    let first = target / chunk;
    let last = (target + VIEW_ROWS - 1).min(highlighter.line_starts.len() - 1) / chunk;
    let mut rows = Vec::new();
    for index in first..=last {
        rows.extend(
            highlighter
                .highlight_approximate(index, false)
                .expect("chunk")
                .rows,
        );
    }
    let skip = target - first * chunk;
    rows.into_iter().skip(skip).take(VIEW_ROWS).collect()
}

fn differing(left: &[String], right: &[String]) -> usize {
    left.iter().zip(right).filter(|(a, b)| a != b).count()
}

/// Every measurement on one fixture, printed as `key=value` lines.
#[test]
#[ignore = "C631 spike measurement; run in release with OV_C631_FILE"]
fn c631_measure() {
    let (path, source, starts, target) = fixture();
    let reps = reps();
    let lines = starts.len();
    let assets = Assets::load();
    let theme = assets.theme(None);
    println!(
        "file={} lines={lines} bytes={} target_line={}",
        path.display(),
        source.len(),
        target + 1
    );

    // Question 1: whole parse, viewport query over the tree, full query pass.
    let colouring = rust_colouring(theme, true);
    let mut parser = rust_parser();
    let mut cursor = QueryCursor::new();
    let parses: Vec<Duration> = (0..reps)
        .map(|_| time(|| parser.parse(&source, None).expect("parse")).1)
        .collect();
    println!("ts.parse_whole_ms={}", ms(median(parses)));
    let heap = c_heap();
    let tree = parser.parse(&source, None).expect("parse");
    parser.reset();
    let tree_bytes = c_heap().saturating_sub(heap);
    println!(
        "ts.tree_heap_bytes={tree_bytes} ts.tree_bytes_per_source_byte={:.1}",
        tree_bytes as f64 / source.len() as f64
    );
    let chunk = super::super::CHUNK;
    let view = target..(target + VIEW_ROWS).min(lines);
    let viewport: Vec<Duration> = (0..reps)
        .map(|_| time(|| colouring.rows(&tree, &source, 0, &starts, view.clone(), &mut cursor)).1)
        .collect();
    println!("ts.query_viewport_ms={}", ms(median(viewport)));
    let chunk_times: Vec<Duration> = (0..lines.div_ceil(chunk))
        .map(|index| {
            let range = index * chunk..((index + 1) * chunk).min(lines);
            time(|| colouring.rows(&tree, &source, 0, &starts, range, &mut cursor)).1
        })
        .collect();
    let all_chunks: Duration = chunk_times.iter().sum();
    println!(
        "ts.query_chunk_median_ms={} ts.query_all_chunks_ms={}",
        ms(median(chunk_times)),
        ms(all_chunks)
    );
    let whole_rows = colouring.rows(&tree, &source, 0, &starts, 0..lines, &mut cursor);
    let full: Vec<Duration> = (0..reps.min(3))
        .map(|_| time(|| colouring.rows(&tree, &source, 0, &starts, 0..lines, &mut cursor)).1)
        .collect();
    println!("ts.query_whole_file_ms={}", ms(median(full)));
    // Question 2: the outline walked from the same whole tree.
    let walks: Vec<Duration> = (0..reps.min(3))
        .map(|_| time(|| crate::source_outline::rust_declarations(tree.root_node(), &source)).1)
        .collect();
    println!("outline.walk_whole_tree_ms={}", ms(median(walks)));
    let (_, drop_time) = time(|| drop(tree));
    println!("ts.drop_tree_ms={}", ms(drop_time));

    // The outline as the source view prepares it today (pieces for large files).
    let mode = crate::mode::mode_for(&path);
    let outline: Vec<Duration> = (0..reps.min(3))
        .map(|_| time(|| crate::source_outline::parse(mode, &source)).1)
        .collect();
    println!("outline.parse_today_ms={}", ms(median(outline)));

    // Syntect: per-chunk exact times over a full pass, warm assets.
    let mut highlighter = assets
        .highlighter(&source, &path, None, None)
        .expect("highlighter");
    let mut syntect_chunks = Vec::new();
    for index in 0..highlighter.chunk_count() {
        let (_, took) = time(|| highlighter.highlight(index, true, false).expect("chunk"));
        syntect_chunks.push(took);
    }
    let syntect_full: Duration = syntect_chunks.iter().sum();
    println!(
        "syntect.chunk0_ms={} syntect.chunk_median_ms={} syntect.full_pass_ms={}",
        ms(syntect_chunks[0]),
        ms(median(syntect_chunks.clone())),
        ms(syntect_full)
    );
    let approximate: Vec<Duration> = (0..reps)
        .map(|_| time(|| syntect_approximate(&assets, &source, &path, target)).1)
        .collect();
    println!(
        "syntect.approximate_viewport_ms={}",
        ms(median(approximate))
    );

    // Question 3: partial parses for the viewport.
    for rule in [WindowRule::Indent, WindowRule::Item, WindowRule::Grow] {
        let samples: Vec<Duration> = (0..reps)
            .map(|_| {
                time(|| {
                    let (tree, base, _) =
                        partial(&mut parser, &source, &starts, target, view.end, rule);
                    colouring.rows(&tree, &source, base, &starts, view.clone(), &mut cursor)
                })
                .1
            })
            .collect();
        let (tree, base, window) = partial(&mut parser, &source, &starts, target, view.end, rule);
        let start = window.start;
        let rows = colouring.rows(&tree, &source, base, &starts, view.clone(), &mut cursor);
        let included: Vec<Duration> = (0..reps)
            .map(|_| {
                time(|| {
                    let tree = parse_included(&mut parser, &source, &starts, window.clone());
                    colouring.rows(&tree, &source, 0, &starts, view.clone(), &mut cursor)
                })
                .1
            })
            .collect();
        let tree = parse_included(&mut parser, &source, &starts, window.clone());
        let included_rows = colouring.rows(&tree, &source, 0, &starts, view.clone(), &mut cursor);
        if std::env::var_os("OV_C631_SHOW").is_some() {
            for (offset, (partial, whole)) in rows.iter().zip(&whole_rows[view.clone()]).enumerate()
            {
                if partial != whole {
                    println!(
                        "  line {}\n    partial {partial:?}\n    whole   {whole:?}",
                        target + offset + 1
                    );
                }
            }
        }
        println!(
            "ts.partial.{rule:?} window_lines={} window_start_line={} parse_and_query_ms={} included_ranges_ms={} rows_differing_from_whole={} included_differs_from_window={}",
            window.len(),
            start + 1,
            ms(median(samples)),
            ms(median(included)),
            differing(&rows, &whole_rows[view.clone()]),
            differing(&rows, &included_rows),
        );
    }
}

/// One cold first use in a fresh process, chosen by `OV_C631_COLD`:
/// `ts-first` (query, parser, whole parse, first chunk), `ts-first-partial`
/// (query, parser, parse of the first chunk's window), `syntect-first`
/// (assets, then the first chunk), `ts-deep-partial`, `ts-deep-whole` and
/// `syntect-deep` (the viewport at `OV_C631_LINE`).
#[test]
#[ignore = "C631 spike measurement; one sample per process"]
fn c631_cold() {
    let (path, source, starts, target) = fixture();
    let case = std::env::var("OV_C631_COLD").expect("OV_C631_COLD names a case");
    let lines = starts.len();
    let chunk = super::super::CHUNK;
    let begin = Instant::now();
    let (assets, assets_time) = time(Assets::load);
    let theme = assets.theme(None);
    let mut cursor = QueryCursor::new();
    let (first, view) = match case.as_str() {
        "ts-first" | "ts-first-partial" | "syntect-first" => (0, 0..chunk.min(lines)),
        _ => (target, target..(target + VIEW_ROWS).min(lines)),
    };
    let start = Instant::now();
    let mut steps = Vec::new();
    let rows = match case.as_str() {
        "ts-first" | "ts-deep-whole" => {
            let (colouring, query) = time(|| rust_colouring(theme, true));
            let mut parser = rust_parser();
            let (tree, parse) = time(|| parser.parse(&source, None).expect("parse"));
            let (rows, query_time) =
                time(|| colouring.rows(&tree, &source, 0, &starts, view.clone(), &mut cursor));
            steps.push(("query_compile", query));
            steps.push(("parse", parse));
            steps.push(("highlight", query_time));
            rows
        }
        "ts-first-partial" | "ts-deep-partial" => {
            let (colouring, query) = time(|| rust_colouring(theme, true));
            let mut parser = rust_parser();
            let ((tree, base, _), parse) = time(|| {
                partial(
                    &mut parser,
                    &source,
                    &starts,
                    first,
                    view.end,
                    WindowRule::Grow,
                )
            });
            let (rows, query_time) =
                time(|| colouring.rows(&tree, &source, base, &starts, view.clone(), &mut cursor));
            steps.push(("query_compile", query));
            steps.push(("parse", parse));
            steps.push(("highlight", query_time));
            rows
        }
        "syntect-first" => {
            let mut highlighter = assets
                .highlighter(&source, &path, None, None)
                .expect("highlighter");
            let (rows, took) = time(|| {
                highlighter
                    .highlight(0, true, false)
                    .expect("chunk")
                    .expect("rows")
                    .rows
            });
            steps.push(("chunk", took));
            rows
        }
        "syntect-deep" => {
            let (rows, took) = time(|| syntect_approximate(&assets, &source, &path, target));
            steps.push(("approximate", took));
            rows
        }
        other => panic!("unknown case {other}"),
    };
    let coloured = start.elapsed();
    assert_eq!(rows.len(), view.len());
    let steps: Vec<String> = steps
        .iter()
        .map(|(name, took)| format!("{name}_ms={}", ms(*took)))
        .collect();
    println!(
        "cold case={case} assets_ms={} coloured_after_assets_ms={} total_ms={} {}",
        ms(assets_time),
        ms(coloured),
        ms(begin.elapsed()),
        steps.join(" ")
    );
}

/// How often a partial parse colours a viewport differently from the whole
/// parse, sampled every `OV_C631_STEP` lines (default 41), next to the same
/// count for syntect's approximate rows against its exact rows.
#[test]
#[ignore = "C631 spike measurement; run in release with OV_C631_FILE"]
fn c631_partial_sweep() {
    let (path, source, starts, _) = fixture();
    let step = std::env::var("OV_C631_STEP")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(41);
    let lines = starts.len();
    let assets = Assets::load();
    let theme = assets.theme(None);
    let colouring = rust_colouring(theme, true);
    let mut parser = rust_parser();
    let mut cursor = QueryCursor::new();
    let tree = parser.parse(&source, None).expect("parse");
    let whole = colouring.rows(&tree, &source, 0, &starts, 0..lines, &mut cursor);
    drop(tree);
    let exact = syntect_all_rows(&assets, &source, &path);
    let targets: Vec<usize> = (LOOKBACK..lines.saturating_sub(VIEW_ROWS))
        .step_by(step)
        .collect();
    for rule in [WindowRule::Indent, WindowRule::Item, WindowRule::Grow] {
        let (mut views, mut rows_wrong, mut worst, mut parse_lines) = (0, 0, (0, 0), 0);
        for &target in &targets {
            let view = target..target + VIEW_ROWS;
            let (tree, base, window) =
                partial(&mut parser, &source, &starts, target, view.end, rule);
            let start = window.start;
            parse_lines += window.len();
            let rows = colouring.rows(&tree, &source, base, &starts, view.clone(), &mut cursor);
            let wrong = differing(&rows, &whole[view]);
            if wrong > 0 {
                views += 1;
                rows_wrong += wrong;
                if wrong > worst.0 {
                    worst = (wrong, target + 1);
                }
                if std::env::var_os("OV_C631_SHOW").is_some() {
                    println!(
                        "  {rule:?} target={} start={} wrong_rows={wrong}",
                        target + 1,
                        start + 1
                    );
                }
            }
        }
        println!(
            "sweep ts.{rule:?} viewports={} wrong_viewports={views} wrong_rows={rows_wrong} worst_rows={} worst_line={} mean_window_lines={}",
            targets.len(),
            worst.0,
            worst.1,
            parse_lines / targets.len().max(1)
        );
    }
    let (mut views, mut rows_wrong) = (0, 0);
    for &target in &targets {
        let rows = syntect_approximate(&assets, &source, &path, target);
        let wrong = differing(&rows, &exact[target..target + VIEW_ROWS]);
        if wrong > 0 {
            views += 1;
            rows_wrong += wrong;
        }
    }
    println!(
        "sweep syntect.approximate viewports={} wrong_viewports={views} wrong_rows={rows_wrong}",
        targets.len()
    );
}

/// Write the viewport at `OV_C631_LINE` coloured both ways to
/// `OV_C631_OUT`.{ts,syntect}.ansi, for screenshots.
#[test]
#[ignore = "C631 spike output for screenshots"]
fn c631_render() {
    let (path, source, starts, target) = fixture();
    let out = std::env::var("OV_C631_OUT").expect("OV_C631_OUT names an output prefix");
    let assets = Assets::load();
    let theme = assets.theme(None);
    let colouring = rust_colouring(theme, std::env::var_os("OV_C631_PLAIN_QUERY").is_none());
    let mut parser = rust_parser();
    let mut cursor = QueryCursor::new();
    let tree = parser.parse(&source, None).expect("parse");
    let view = target..(target + VIEW_ROWS).min(starts.len());
    let ts = colouring.rows(&tree, &source, 0, &starts, view.clone(), &mut cursor);
    let syntect = syntect_all_rows(&assets, &source, &path)[view].to_vec();
    std::fs::write(format!("{out}.ts.ansi"), ts.join("\n") + "\n").unwrap();
    std::fs::write(format!("{out}.syntect.ansi"), syntect.join("\n") + "\n").unwrap();
}

/// Synthetic sources where a construct opened above the partial window
/// closes inside the viewport, printed as wrong-row counts for the partial
/// tree-sitter parse and for syntect's approximate rows.
#[test]
#[ignore = "C631 spike measurement"]
fn c631_error_cases() {
    let code = |name: &str, count: usize| -> String {
        (0..count)
            .map(|i| format!("fn {name}_{i}(value: u32) -> u32 {{\n    let text = \"s{i}\";\n    value + {i} // note\n}}\n"))
            .collect()
    };
    let cases: Vec<(&str, String, &str)> = vec![
        (
            "block comment opened 300 lines above",
            format!(
                "{}/*\n{}*/\n{}",
                code("head", 20),
                code("fake", 75),
                code("after", 20)
            ),
            "*/",
        ),
        (
            "block comment opened 100 lines above",
            format!(
                "{}/*\n{}*/\n{}",
                code("head", 100),
                code("fake", 25),
                code("after", 20)
            ),
            "*/",
        ),
        (
            "raw string opened 300 lines above",
            format!(
                "{}const DOC: &str = r#\"\n{}\"#;\n{}",
                code("head", 20),
                code("fake", 75),
                code("after", 20)
            ),
            "\"#;",
        ),
        (
            "string opened 300 lines above",
            format!(
                "{}const DOC: &str = \"\n{}\";\n{}",
                code("head", 20),
                code("fake", 75).replace('"', "'"),
                code("after", 20)
            ),
            "\";",
        ),
        (
            "indented block comment in a function",
            format!(
                "{}fn outer() {{\n    /*\n{}    */\n    let done = 1;\n}}\n{}",
                code("head", 20),
                code("fake", 75),
                code("after", 20)
            ),
            "    */",
        ),
    ];
    let assets = Assets::load();
    let theme = assets.theme(None);
    let colouring = rust_colouring(theme, true);
    let mut parser = rust_parser();
    let mut cursor = QueryCursor::new();
    let path = Path::new("case.rs");
    for (name, text, closer) in cases {
        let source = text.into_bytes();
        let starts = crate::resource::line_starts(&source);
        let lines = starts.len();
        let close = (0..lines)
            .find(|line| line_bytes(&source, &starts, *line).starts_with(closer.as_bytes()))
            .expect("closer line");
        let target = close - 10;
        let view = target..target + VIEW_ROWS;
        let tree = parser.parse(&source, None).expect("parse");
        let whole = colouring.rows(&tree, &source, 0, &starts, view.clone(), &mut cursor);
        let exact = syntect_all_rows(&assets, &source, path);
        let approximate = syntect_approximate(&assets, &source, path, target);
        for rule in [WindowRule::Indent, WindowRule::Item, WindowRule::Grow] {
            let (tree, base, window) =
                partial(&mut parser, &source, &starts, target, view.end, rule);
            let rows = colouring.rows(&tree, &source, base, &starts, view.clone(), &mut cursor);
            let wrong: Vec<usize> = (0..VIEW_ROWS)
                .filter(|row| rows[*row] != whole[*row])
                .collect();
            let after = wrong.iter().filter(|row| target + **row > close).count();
            println!(
                "case=\"{name}\" ts.{rule:?} window={}..{} wrong_rows={} wrong_after_closer={after} has_error={}",
                window.start + 1,
                window.end,
                wrong.len(),
                tree.root_node().has_error()
            );
        }
        let wrong: Vec<usize> = (0..VIEW_ROWS)
            .filter(|row| approximate[*row] != exact[target + *row])
            .collect();
        let after = wrong.iter().filter(|row| target + **row > close).count();
        println!(
            "case=\"{name}\" syntect.approximate wrong_rows={} wrong_after_closer={after}",
            wrong.len()
        );
        if std::env::var_os("OV_C631_SHOW").is_some() {
            let (tree, base, _) = partial(
                &mut parser,
                &source,
                &starts,
                target,
                view.end,
                WindowRule::Item,
            );
            let rows = colouring.rows(&tree, &source, base, &starts, view.clone(), &mut cursor);
            let out = std::env::var("OV_C631_SHOW").unwrap();
            let slug: String = name
                .chars()
                .map(|c| if c.is_alphanumeric() { c } else { '-' })
                .collect();
            std::fs::write(format!("{out}/{slug}.partial.ansi"), rows.join("\n") + "\n").unwrap();
            std::fs::write(format!("{out}/{slug}.whole.ansi"), whole.join("\n") + "\n").unwrap();
        }
    }
}

/// Every grammar crate's highlight query (and the shipped injection
/// queries), by name, with its language.
fn grammar_queries() -> Vec<(&'static str, Language, String)> {
    let javascript_typescript = format!(
        "{}\n{}",
        tree_sitter_typescript::HIGHLIGHTS_QUERY,
        tree_sitter_javascript::HIGHLIGHT_QUERY
    );
    let javascript_jsx = format!(
        "{}\n{}",
        tree_sitter_javascript::JSX_HIGHLIGHT_QUERY,
        tree_sitter_javascript::HIGHLIGHT_QUERY
    );
    vec![
        (
            "rust",
            tree_sitter_rust::LANGUAGE.into(),
            tree_sitter_rust::HIGHLIGHTS_QUERY.to_owned(),
        ),
        (
            "rust injections",
            tree_sitter_rust::LANGUAGE.into(),
            tree_sitter_rust::INJECTIONS_QUERY.to_owned(),
        ),
        (
            "c",
            tree_sitter_c::LANGUAGE.into(),
            tree_sitter_c::HIGHLIGHT_QUERY.to_owned(),
        ),
        (
            "bash",
            tree_sitter_bash::LANGUAGE.into(),
            tree_sitter_bash::HIGHLIGHT_QUERY.to_owned(),
        ),
        (
            "sql",
            tree_sitter_sequel::LANGUAGE.into(),
            tree_sitter_sequel::HIGHLIGHTS_QUERY.to_owned(),
        ),
        (
            "elisp",
            tree_sitter_elisp::LANGUAGE.into(),
            tree_sitter_elisp::HIGHLIGHTS_QUERY.to_owned(),
        ),
        (
            "go",
            tree_sitter_go::LANGUAGE.into(),
            tree_sitter_go::HIGHLIGHTS_QUERY.to_owned(),
        ),
        (
            "javascript",
            tree_sitter_javascript::LANGUAGE.into(),
            javascript_jsx,
        ),
        (
            "javascript injections",
            tree_sitter_javascript::LANGUAGE.into(),
            tree_sitter_javascript::INJECTIONS_QUERY.to_owned(),
        ),
        (
            "typescript",
            tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
            javascript_typescript,
        ),
        (
            "json",
            tree_sitter_json::LANGUAGE.into(),
            tree_sitter_json::HIGHLIGHTS_QUERY.to_owned(),
        ),
        (
            "python",
            tree_sitter_python::LANGUAGE.into(),
            tree_sitter_python::HIGHLIGHTS_QUERY.to_owned(),
        ),
        (
            "toml",
            tree_sitter_toml_ng::LANGUAGE.into(),
            tree_sitter_toml_ng::HIGHLIGHTS_QUERY.to_owned(),
        ),
    ]
}

/// Which grammar crates ship a highlight query that compiles against the
/// linked tree-sitter, how long it takes to compile, and which of its
/// captures the scope map leaves plain.
#[test]
#[ignore = "C631 spike measurement"]
fn c631_grammar_queries() {
    for (name, language, source) in grammar_queries() {
        let source = source.as_str();
        let (query, took) = time(|| Query::new(&language, source));
        match query {
            Ok(query) => {
                let plain: Vec<&str> = query
                    .capture_names()
                    .iter()
                    .copied()
                    .filter(|capture| scope_for(capture).is_none() && !capture.starts_with('_'))
                    .collect();
                println!(
                    "grammar={name} compile_ms={} captures={} unmapped={plain:?}",
                    ms(took),
                    query.capture_names().len()
                );
            }
            Err(error) => println!("grammar={name} error={error}"),
        }
    }
}

// C633: where the cold query compile goes, and a node-kind table for the
// single-node rules.

/// One top-level pattern of a highlight query, as written.
#[derive(Clone, Debug, PartialEq)]
struct QueryPattern<'a> {
    text: &'a str,
    class: PatternClass,
}

/// How a pattern matches: one node by kind alone, or anything more.
#[derive(Clone, Debug, PartialEq)]
enum PatternClass {
    /// A node kind, an anonymous token, or an alternation of them, with one
    /// capture and nothing else: `(kind) @c`, `"tok" @c`, `["a" (b)] @c`.
    /// Each entry is a kind and whether it is named.
    Single {
        kinds: Vec<(String, bool)>,
        capture: String,
    },
    /// Fields, parents, children or anchors, without predicates.
    Contextual,
    /// Anything with a `#match?`, `#eq?` or other predicate.
    Predicate,
}

#[derive(Debug, PartialEq)]
enum QueryToken<'a> {
    Open(char),
    Close(char),
    Str(String),
    Capture(&'a str),
    Word(&'a str),
}

/// Tokens of a pattern's text; comments and whitespace dropped.
fn query_tokens(text: &str) -> Vec<QueryToken<'_>> {
    let bytes = text.as_bytes();
    let mut tokens = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        let byte = bytes[at];
        match byte {
            b';' => {
                while at < bytes.len() && bytes[at] != b'\n' {
                    at += 1;
                }
            }
            b'(' | b'[' => {
                tokens.push(QueryToken::Open(byte as char));
                at += 1;
            }
            b')' | b']' => {
                tokens.push(QueryToken::Close(byte as char));
                at += 1;
            }
            b'"' => {
                // Escapes as tree-sitter's query parser reads them.
                let mut value = Vec::new();
                at += 1;
                while bytes[at] != b'"' {
                    if bytes[at] == b'\\' {
                        at += 1;
                        value.push(match bytes[at] {
                            b'n' => b'\n',
                            b'r' => b'\r',
                            b't' => b'\t',
                            b'0' => b'\0',
                            other => other,
                        });
                    } else {
                        value.push(bytes[at]);
                    }
                    at += 1;
                }
                at += 1;
                tokens.push(QueryToken::Str(
                    String::from_utf8(value).expect("query strings are UTF-8"),
                ));
            }
            _ if byte.is_ascii_whitespace() => at += 1,
            _ => {
                let start = at;
                while at < bytes.len()
                    && !bytes[at].is_ascii_whitespace()
                    && !matches!(bytes[at], b'(' | b')' | b'[' | b']' | b'"' | b';')
                {
                    at += 1;
                }
                let word = &text[start..at];
                tokens.push(match word.strip_prefix('@') {
                    Some(name) => QueryToken::Capture(name),
                    None => QueryToken::Word(word),
                });
            }
        }
    }
    tokens
}

fn classify_pattern(text: &str) -> PatternClass {
    let tokens = query_tokens(text);
    if tokens
        .iter()
        .any(|token| matches!(token, QueryToken::Word(word) if word.starts_with('#')))
    {
        return PatternClass::Predicate;
    }
    // One item: `(kind)` or `"tok"`; returns it and the tokens it used.
    let item = |tokens: &[QueryToken<'_>]| -> Option<((String, bool), usize)> {
        match tokens {
            [QueryToken::Str(token), ..] => Some(((token.clone(), false), 1)),
            [QueryToken::Open('('), QueryToken::Word(kind), QueryToken::Close(')'), ..]
                if *kind != "_" && !kind.ends_with(':') =>
            {
                Some(((kind.to_string(), true), 3))
            }
            _ => None,
        }
    };
    let (kinds, used) = if let Some(QueryToken::Open('[')) = tokens.first() {
        let mut kinds = Vec::new();
        let mut at = 1;
        loop {
            if let Some(QueryToken::Close(']')) = tokens.get(at) {
                break (kinds, at + 1);
            }
            match item(&tokens[at..]) {
                Some((kind, used)) => {
                    kinds.push(kind);
                    at += used;
                }
                None => return PatternClass::Contextual,
            }
        }
    } else {
        match item(&tokens) {
            Some((kind, used)) => (vec![kind], used),
            None => return PatternClass::Contextual,
        }
    };
    match &tokens[used..] {
        [QueryToken::Capture(capture)] => PatternClass::Single {
            kinds,
            capture: capture.to_string(),
        },
        _ => PatternClass::Contextual,
    }
}

/// The top-level patterns of `query` in order, split without compiling it:
/// a pattern is one top-level item and the captures and quantifiers after it.
fn split_patterns(query: &str) -> Vec<QueryPattern<'_>> {
    let bytes = query.as_bytes();
    let mut spans: Vec<Range<usize>> = Vec::new();
    let (mut depth, mut at) = (0usize, 0);
    while at < bytes.len() {
        let byte = bytes[at];
        match byte {
            b';' => {
                while at < bytes.len() && bytes[at] != b'\n' {
                    at += 1;
                }
                continue;
            }
            b'"' => {
                if depth == 0 {
                    spans.push(at..at);
                }
                at += 1;
                while bytes[at] != b'"' {
                    at += 1 + usize::from(bytes[at] == b'\\');
                }
            }
            b'(' | b'[' => {
                if depth == 0 {
                    spans.push(at..at);
                }
                depth += 1;
            }
            b')' | b']' => depth -= 1,
            _ => {}
        }
        at += 1;
        if !byte.is_ascii_whitespace() {
            if let Some(span) = spans.last_mut() {
                span.end = at;
            }
        }
    }
    spans
        .into_iter()
        .map(|span| {
            let text = &query[span];
            QueryPattern {
                text,
                class: classify_pattern(text),
            }
        })
        .collect()
}

/// `text` with every `(#predicate ...)` group removed.
fn strip_predicates(text: &str) -> String {
    let mut out = String::new();
    let bytes = text.as_bytes();
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == b'(' && bytes.get(at + 1) == Some(&b'#') {
            let mut depth = 0;
            loop {
                match bytes[at] {
                    b'(' => depth += 1,
                    b')' => {
                        depth -= 1;
                        if depth == 0 {
                            at += 1;
                            break;
                        }
                    }
                    b'"' => {
                        at += 1;
                        while bytes[at] != b'"' {
                            at += 1 + usize::from(bytes[at] == b'\\');
                        }
                    }
                    _ => {}
                }
                at += 1;
            }
        } else {
            out.push(bytes[at] as char);
            at += 1;
        }
    }
    out
}

fn rust_full_query() -> String {
    format!("{RUST_REFINE}\n{}", tree_sitter_rust::HIGHLIGHTS_QUERY)
}

fn join_patterns<'a>(patterns: impl IntoIterator<Item = &'a QueryPattern<'a>>) -> String {
    patterns
        .into_iter()
        .map(|pattern| pattern.text)
        .collect::<Vec<_>>()
        .join("\n")
}

/// The splitter finds the same patterns, at the same offsets, as
/// tree-sitter's own compile.
#[test]
fn c633_split_matches_tree_sitter() {
    let query = rust_full_query();
    let patterns = split_patterns(&query);
    let language: Language = tree_sitter_rust::LANGUAGE.into();
    let compiled = Query::new(&language, &query).expect("query compiles");
    assert_eq!(patterns.len(), compiled.pattern_count());
    for (index, pattern) in patterns.iter().enumerate() {
        let start = pattern.text.as_ptr() as usize - query.as_ptr() as usize;
        assert_eq!(start, compiled.start_byte_for_pattern(index), "{pattern:?}");
    }
    let single = patterns
        .iter()
        .filter(|pattern| matches!(pattern.class, PatternClass::Single { .. }))
        .count();
    assert!(single > patterns.len() / 2, "{single} single-node patterns");
    assert_eq!(
        classify_pattern("[\"fn\" (crate)] @keyword"),
        PatternClass::Single {
            kinds: vec![("fn".into(), false), ("crate".into(), true)],
            capture: "keyword".into()
        }
    );
    assert_eq!(
        classify_pattern("(use_list (self) @keyword)"),
        PatternClass::Contextual
    );
    assert_eq!(
        classify_pattern("((identifier) @c (#match? @c \"^[A-Z]\"))"),
        PatternClass::Predicate
    );
    Query::new(&language, &strip_predicates(&query)).expect("stripped query compiles");
}

/// Prints the pattern classes of the Rust query with counts.
#[test]
#[ignore = "C633 measurement"]
fn c633_classes() {
    let query = rust_full_query();
    let patterns = split_patterns(&query);
    let mut counts = [0usize; 3];
    let mut kinds = 0;
    for pattern in &patterns {
        match &pattern.class {
            PatternClass::Single { kinds: list, .. } => {
                counts[0] += 1;
                kinds += list.len();
            }
            PatternClass::Contextual => counts[1] += 1,
            PatternClass::Predicate => counts[2] += 1,
        }
        if std::env::var_os("OV_C633_SHOW").is_some() {
            println!("{:?}\t{}", pattern.class, pattern.text.replace('\n', " "));
        }
    }
    println!(
        "patterns={} single={} single_kinds={kinds} contextual={} predicate={}",
        patterns.len(),
        counts[0],
        counts[1],
        counts[2]
    );
}

/// One cold compile in a fresh process, chosen by `OV_C633_CASE`: `all`,
/// `crate`, `single`, `rest` (contextual and predicate), `contextual`,
/// `predicate`, `rest-nopred`, `all-nopred`, `split-N` (all patterns in N
/// consecutive queries, compiled in turn), `rest-split-N`, `resolve` (look up
/// every single-node kind's ID) and `all-twice` (a second, warm compile).
#[test]
#[ignore = "C633 measurement; one sample per process"]
fn c633_compile_cold() {
    let case = std::env::var("OV_C633_CASE").expect("OV_C633_CASE names a case");
    let full = rust_full_query();
    let patterns = split_patterns(&full);
    let pick = |keep: &dyn Fn(&PatternClass) -> bool| {
        join_patterns(patterns.iter().filter(|pattern| keep(&pattern.class)))
    };
    let single = |class: &PatternClass| matches!(class, PatternClass::Single { .. });
    let language: Language = tree_sitter_rust::LANGUAGE.into();
    let compile = |text: &str| {
        let (query, took) = time(|| Query::new(&language, text).expect("query compiles"));
        (query.pattern_count(), took)
    };
    let chunks = |list: &[&QueryPattern<'_>], count: usize| -> (usize, Duration) {
        let size = list.len().div_ceil(count);
        list.chunks(size)
            .map(|chunk| compile(&join_patterns(chunk.iter().copied())))
            .fold((0, Duration::ZERO), |(n, t), (m, u)| (n + m, t + u))
    };
    let all: Vec<&QueryPattern<'_>> = patterns.iter().collect();
    let rest: Vec<&QueryPattern<'_>> = patterns.iter().filter(|p| !single(&p.class)).collect();
    let (count, took) = match case.as_str() {
        "all" => compile(&full),
        "crate" => compile(tree_sitter_rust::HIGHLIGHTS_QUERY),
        "single" => compile(&pick(&single)),
        "rest" => compile(&pick(&|class| !single(class))),
        "contextual" => compile(&pick(&|class| *class == PatternClass::Contextual)),
        "predicate" => compile(&pick(&|class| *class == PatternClass::Predicate)),
        "rest-nopred" => compile(&strip_predicates(&pick(&|class| !single(class)))),
        "all-nopred" => compile(&strip_predicates(&full)),
        "all-twice" => {
            compile(&full);
            compile(&full)
        }
        "resolve" => {
            let (ids, took) = time(|| {
                patterns
                    .iter()
                    .filter_map(|pattern| match &pattern.class {
                        PatternClass::Single { kinds, .. } => Some(kinds),
                        _ => None,
                    })
                    .flatten()
                    .map(|(kind, named)| language.id_for_node_kind(kind, *named))
                    .collect::<Vec<u16>>()
            });
            assert!(ids.iter().all(|id| *id != 0), "every kind resolves");
            (ids.len(), took)
        }
        other => match (
            other.strip_prefix("split-"),
            other.strip_prefix("rest-split-"),
        ) {
            (Some(count), _) => chunks(&all, count.parse().expect("split count")),
            (_, Some(count)) => chunks(&rest, count.parse().expect("split count")),
            _ => panic!("unknown case {other}"),
        },
    };
    println!("c633 case={case} patterns={count} ms={}", ms(took));
}

/// Warm, in one process: the compile time of a trivial query, of each
/// contextual or predicate pattern alone, and of the residual query without
/// each one in turn (median of `OV_C631_REPS`).
#[test]
#[ignore = "C633 measurement"]
fn c633_pattern_costs() {
    let full = rust_full_query();
    let patterns = split_patterns(&full);
    let language: Language = tree_sitter_rust::LANGUAGE.into();
    let reps = reps();
    let cost = |text: &str| {
        median(
            (0..reps)
                .map(|_| time(|| Query::new(&language, text).expect("query compiles")).1)
                .collect(),
        )
    };
    cost(&full);
    println!("trivial ms={}", ms(cost("(identifier) @x")));
    let rest: Vec<&QueryPattern<'_>> = patterns
        .iter()
        .filter(|pattern| !matches!(pattern.class, PatternClass::Single { .. }))
        .collect();
    let residual = join_patterns(rest.iter().copied());
    println!("rest ms={}", ms(cost(&residual)));
    for (index, pattern) in rest.iter().enumerate() {
        let others = join_patterns(
            rest.iter()
                .enumerate()
                .filter(|(other, _)| *other != index)
                .map(|(_, pattern)| *pattern),
        );
        // Interleaved, so drift in clock speed cancels.
        let (mut with, mut without) = (Vec::new(), Vec::new());
        for _ in 0..reps {
            with.push(time(|| Query::new(&language, &residual).expect("compiles")).1);
            without.push(time(|| Query::new(&language, &others).expect("compiles")).1);
        }
        let (whole, without) = (median(with), median(without));
        println!(
            "alone_ms={} saved_ms={} {}",
            ms(cost(pattern.text)),
            ms(whole.saturating_sub(without)),
            pattern
                .text
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        );
    }
}
