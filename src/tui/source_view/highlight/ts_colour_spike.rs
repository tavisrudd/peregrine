//! C631, C633 and C641 spikes, test-only: tree-sitter colouring measured
//! against syntect and against tree-sitter's compiled `Query`.
//!
//! The viewer's tree-sitter colouring is [`super::ts_colour`]; the generated
//! matchers and their generator are in `crate::ts_highlight`. The ignored
//! tests here print measurements:
//!
//! ```sh
//! # every measurement on one file, viewport at line 60,892 (1-based)
//! PERE_TS_SPIKE_FILE=~/.cache/peregrine-fixtures/deep-open-timing/huge.rs PERE_TS_SPIKE_LINE=60892 \
//!   scripts/guarded-cargo test --release c631_measure -- --ignored --nocapture
//! # one cold first use in this process (run the test binary once per sample)
//! PERE_TS_SPIKE_FIRST_USE_CASE=ts-first ... c631_cold -- --ignored --nocapture
//! PERE_TS_SPIKE_PARTIAL_CASE=gen-deep-partial ... c641_cold -- --ignored --nocapture
//! # C633: one cold compile of a query variant per process; pattern classes
//! PERE_TS_SPIKE_COMPILE_CASE=rest ... c633_compile_cold -- --ignored --nocapture
//! ... c633_classes c633_pattern_costs -- --ignored --nocapture
//! ```

use std::{
    ops::Range,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use crate::mode::ModeCapabilities as _;
use syntect::highlighting::Theme;
use tree_sitter::{
    Language, Parser, Point, Query, QueryCursor, Range as TsRange, StreamingIterator, Tree,
};

use super::Assets;
use super::ts_colour::{
    LOOKBACK, WindowRule,
    oracle::{Colouring, GeneratedRows, VIEW_ROWS, parser as grammar_parser},
    partial, scope_for,
};
use crate::ts_highlight::generator::{QueryToken, generated, grammar_queries, query_tokens};

/// The Rust query with its refinements, or the crate's query alone.
fn rust_colouring(theme: &Theme, refine: bool) -> Colouring {
    if refine {
        Colouring::new(generated("rust"), theme)
    } else {
        Colouring::with_query(
            &generated("rust").language(),
            tree_sitter_rust::HIGHLIGHTS_QUERY,
            theme,
        )
    }
}

fn rust_generated(theme: &Theme) -> GeneratedRows {
    GeneratedRows::new(generated("rust").colour, theme)
}

fn rust_parser() -> Parser {
    grammar_parser(generated("rust"))
}

/// The window parse for the viewport `target..view_end` under `rule`, as
/// (tree, base offset, lines).
fn window(
    parser: &mut Parser,
    source: &[u8],
    starts: &[usize],
    target: usize,
    view_end: usize,
    rule: WindowRule,
) -> (Tree, usize, Range<usize>) {
    let window = partial(parser, source, starts, target, view_end, rule).expect("window parses");
    (window.tree, window.base, window.lines)
}

fn line_bytes<'a>(source: &'a [u8], starts: &[usize], line: usize) -> &'a [u8] {
    let end = starts.get(line + 1).copied().unwrap_or(source.len());
    &source[starts[line]..end]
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
    std::env::var("PERE_TS_SPIKE_REPS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(7)
}

fn fixture() -> (PathBuf, Vec<u8>, Vec<usize>, usize) {
    let path = PathBuf::from(
        std::env::var("PERE_TS_SPIKE_FILE").expect("PERE_TS_SPIKE_FILE names a Rust file"),
    );
    let source = std::fs::read(&path).expect("fixture reads");
    let starts = crate::resource::line_starts(&source);
    let target = std::env::var("PERE_TS_SPIKE_LINE")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .map_or_default(|line| line.saturating_sub(1))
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
#[ignore = "C631 spike measurement; run in release with PERE_TS_SPIKE_FILE"]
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
        .map(|_| time(|| crate::source_outline::parse(mode, &source).unwrap()).1)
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
    for rule in [WindowRule::INDENT, WindowRule::ITEM, WindowRule::GROW] {
        let samples: Vec<Duration> = (0..reps)
            .map(|_| {
                time(|| {
                    let (tree, base, _) =
                        window(&mut parser, &source, &starts, target, view.end, rule);
                    colouring.rows(&tree, &source, base, &starts, view.clone(), &mut cursor)
                })
                .1
            })
            .collect();
        let (tree, base, window) = window(&mut parser, &source, &starts, target, view.end, rule);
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
        if std::env::var_os("PERE_TS_SPIKE_SHOW").is_some() {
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

/// One cold first use in a fresh process, chosen by `PERE_TS_SPIKE_FIRST_USE_CASE`:
/// `ts-first` (query, parser, whole parse, first chunk), `ts-first-partial`
/// (query, parser, parse of the first chunk's window), `syntect-first`
/// (assets, then the first chunk), `ts-deep-partial`, `ts-deep-whole` and
/// `syntect-deep` (the viewport at `PERE_TS_SPIKE_LINE`).
#[test]
#[ignore = "C631 spike measurement; one sample per process"]
fn c631_cold() {
    let (path, source, starts, target) = fixture();
    let case = std::env::var("PERE_TS_SPIKE_FIRST_USE_CASE")
        .expect("PERE_TS_SPIKE_FIRST_USE_CASE names a case");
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
                window(
                    &mut parser,
                    &source,
                    &starts,
                    first,
                    view.end,
                    WindowRule::GROW,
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
/// parse, sampled every `PERE_TS_SPIKE_STEP` lines (default 41), next to the same
/// count for syntect's approximate rows against its exact rows.
#[test]
#[ignore = "C631 spike measurement; run in release with PERE_TS_SPIKE_FILE"]
fn c631_partial_sweep() {
    let (path, source, starts, _) = fixture();
    let step = std::env::var("PERE_TS_SPIKE_STEP")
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
    for rule in [WindowRule::INDENT, WindowRule::ITEM, WindowRule::GROW] {
        let (mut views, mut rows_wrong, mut worst, mut parse_lines) = (0, 0, (0, 0), 0);
        for &target in &targets {
            let view = target..target + VIEW_ROWS;
            let (tree, base, window) =
                window(&mut parser, &source, &starts, target, view.end, rule);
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
                if std::env::var_os("PERE_TS_SPIKE_SHOW").is_some() {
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

/// Write the viewport at `PERE_TS_SPIKE_LINE` coloured both ways to
/// `PERE_TS_SPIKE_OUT`.{ts,syntect}.ansi, for screenshots.
#[test]
#[ignore = "C631 spike output for screenshots"]
fn c631_render() {
    let (path, source, starts, target) = fixture();
    let out = std::env::var("PERE_TS_SPIKE_OUT").expect("PERE_TS_SPIKE_OUT names an output prefix");
    let assets = Assets::load();
    let theme = assets.theme(None);
    let colouring = rust_colouring(
        theme,
        std::env::var_os("PERE_TS_SPIKE_PLAIN_QUERY").is_none(),
    );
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
        for rule in [WindowRule::INDENT, WindowRule::ITEM, WindowRule::GROW] {
            let (tree, base, window) =
                window(&mut parser, &source, &starts, target, view.end, rule);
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
        if std::env::var_os("PERE_TS_SPIKE_SHOW").is_some() {
            let (tree, base, _) = window(
                &mut parser,
                &source,
                &starts,
                target,
                view.end,
                WindowRule::ITEM,
            );
            let rows = colouring.rows(&tree, &source, base, &starts, view.clone(), &mut cursor);
            let out = std::env::var("PERE_TS_SPIKE_SHOW").unwrap();
            let slug: String = name
                .chars()
                .map(|c| if c.is_alphanumeric() { c } else { '-' })
                .collect();
            std::fs::write(format!("{out}/{slug}.partial.ansi"), rows.join("\n") + "\n").unwrap();
            std::fs::write(format!("{out}/{slug}.whole.ansi"), whole.join("\n") + "\n").unwrap();
        }
    }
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
            [
                QueryToken::Open('('),
                QueryToken::Word(kind),
                QueryToken::Close(')'),
                ..,
            ] if *kind != "_" && !kind.ends_with(':') => Some(((kind.to_string(), true), 3)),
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

/// The top-level patterns of `query` in order, with their classes.
fn split_patterns(query: &str) -> Vec<QueryPattern<'_>> {
    crate::ts_highlight::generator::split_patterns(query)
        .into_iter()
        .map(|text| QueryPattern {
            text,
            class: classify_pattern(text),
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
    (generated("rust").query)()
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
        let start =
            pere_text::checked_substr_range(&query, pattern.text, "pattern borrows from query")
                .start;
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
        if std::env::var_os("PERE_TS_SPIKE_COMPILE_SHOW").is_some() {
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

/// One cold compile in a fresh process, chosen by `PERE_TS_SPIKE_COMPILE_CASE`: `all`,
/// `crate`, `single`, `rest` (contextual and predicate), `contextual`,
/// `predicate`, `rest-nopred`, `all-nopred`, `split-N` (all patterns in N
/// consecutive queries, compiled in turn), `rest-split-N`, `resolve` (look up
/// every single-node kind's ID) and `all-twice` (a second, warm compile).
#[test]
#[ignore = "C633 measurement; one sample per process"]
fn c633_compile_cold() {
    let case = std::env::var("PERE_TS_SPIKE_COMPILE_CASE")
        .expect("PERE_TS_SPIKE_COMPILE_CASE names a case");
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
/// each one in turn (median of `PERE_TS_SPIKE_REPS`).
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

// ---------------------------------------------------------------------------
// Measurements.

/// Resolves every kind and field the generated module tests against the
/// linked grammar and checks the IDs: the first-use alternative to the
/// freshness test.
fn verify_ids(language: &Language) {
    for (name, named, id) in crate::ts_highlight::rust::KIND_IDS {
        assert_eq!(language.id_for_node_kind(name, *named), *id, "{name}");
    }
    for (name, id) in crate::ts_highlight::rust::FIELD_IDS {
        assert_eq!(
            language.field_id_for_name(name).map(|id| id.get()),
            Some(*id),
            "{name}"
        );
    }
}

/// One cold first use in a fresh process, chosen by `PERE_TS_SPIKE_PARTIAL_CASE`, on the
/// viewport at `PERE_TS_SPIKE_LINE` of `PERE_TS_SPIKE_FILE`, coloured from a growing
/// window parse: `gen-deep-partial` (the generated matcher),
/// `gen-deep-partial-verify` (the same, resolving and checking every ID
/// first), `query-deep-partial` (`Query::new` on the path, as in C631) and
/// `regex` (compiling the Rust query's `#match?` regexes, which the
/// generated matcher avoids).
#[test]
#[ignore = "C641 measurement; one sample per process"]
fn c641_cold() {
    let (_, source, starts, target) = fixture();
    let case = std::env::var("PERE_TS_SPIKE_PARTIAL_CASE")
        .expect("PERE_TS_SPIKE_PARTIAL_CASE names a case");
    let begin = Instant::now();
    let (assets, assets_time) = time(Assets::load);
    let theme = assets.theme(None);
    let view = target..(target + VIEW_ROWS).min(starts.len());
    let start = Instant::now();
    let mut steps: Vec<(&str, Duration)> = Vec::new();
    let window =
        |parser: &mut Parser| window(parser, &source, &starts, target, view.end, WindowRule::GROW);
    let rows = match case.as_str() {
        "gen-deep-partial" | "gen-deep-partial-verify" => {
            if case.ends_with("verify") {
                let ((), took) = time(|| verify_ids(&generated("rust").language()));
                steps.push(("verify_ids", took));
            }
            let (generated, took) = time(|| rust_generated(theme));
            steps.push(("styles", took));
            let mut parser = rust_parser();
            let ((tree, base, _), parse) = time(|| window(&mut parser));
            let (rows, took) = time(|| generated.rows(&tree, &source, base, &starts, view.clone()));
            steps.push(("parse", parse));
            steps.push(("highlight", took));
            rows
        }
        "query-deep-partial" => {
            let (colouring, took) = time(|| rust_colouring(theme, true));
            steps.push(("query_compile", took));
            let mut parser = rust_parser();
            let mut cursor = QueryCursor::new();
            let ((tree, base, _), parse) = time(|| window(&mut parser));
            let (rows, took) =
                time(|| colouring.rows(&tree, &source, base, &starts, view.clone(), &mut cursor));
            steps.push(("parse", parse));
            steps.push(("highlight", took));
            rows
        }
        "regex" => {
            let ((), took) = time(|| {
                for pattern in ["^[A-Z]", "^[A-Z][A-Z\\d_]+$", "^[A-Z][A-Z\\d_]+$'"] {
                    regex::bytes::Regex::new(pattern).expect("regex compiles");
                }
            });
            steps.push(("regex_compile", took));
            vec![String::new(); view.len()]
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

/// Warm costs in one process, generated matcher against `QueryCursor`, on
/// `PERE_TS_SPIKE_FILE` at `PERE_TS_SPIKE_LINE` (medians of `PERE_TS_SPIKE_REPS`): a 30-row
/// viewport and a 128-line chunk over the whole tree, the whole file's
/// rows, the whole file's captures alone (no rows), and a growing window
/// parse with its viewport.
#[test]
#[ignore = "C641 measurement; run in release"]
fn c641_warm() {
    let (path, source, starts, target) = fixture();
    let reps = reps();
    let lines = starts.len();
    let assets = Assets::load();
    let theme = assets.theme(None);
    let colouring = rust_colouring(theme, true);
    let generated = rust_generated(theme);
    let mut parser = rust_parser();
    let mut cursor = QueryCursor::new();
    let tree = parser.parse(&source, None).expect("parse");
    println!(
        "file={} lines={lines} target_line={}",
        path.display(),
        target + 1
    );
    let median = |samples: Vec<Duration>| ms(median(samples));
    let chunk = super::super::CHUNK;
    let ranges = [
        ("viewport", target..(target + VIEW_ROWS).min(lines)),
        ("chunk", target..(target + chunk).min(lines)),
        ("whole_file", 0..lines),
    ];
    for (name, range) in ranges {
        let (mut query, mut generated_times) = (Vec::new(), Vec::new());
        for _ in 0..reps {
            query.push(
                time(|| colouring.rows(&tree, &source, 0, &starts, range.clone(), &mut cursor)).1,
            );
            generated_times
                .push(time(|| generated.rows(&tree, &source, 0, &starts, range.clone())).1);
        }
        println!(
            "warm.{name} query_ms={} generated_ms={}",
            median(query),
            median(generated_times)
        );
    }
    let (mut query, mut generated_times) = (Vec::new(), Vec::new());
    let mut counts = (0, 0);
    for _ in 0..reps.min(5) {
        query.push(
            time(|| {
                let mut captures = cursor.captures(&colouring.query, tree.root_node(), &source[..]);
                let mut count = 0usize;
                while captures.next().is_some() {
                    count += 1;
                }
                counts.0 = count;
            })
            .1,
        );
        generated_times.push(
            time(|| {
                let mut count = 0usize;
                crate::ts_highlight::generator::generated("rust")
                    .colour
                    .captures(tree.root_node(), &source, 0..usize::MAX, &mut |_, _, _| {
                        count += 1
                    });
                counts.1 = count;
            })
            .1,
        );
    }
    println!(
        "warm.captures_only query_ms={} generated_ms={} query_captures={} generated_captures={}",
        median(query),
        median(generated_times),
        counts.0,
        counts.1
    );
    let view = target..(target + VIEW_ROWS).min(lines);
    let (mut query, mut generated_times) = (Vec::new(), Vec::new());
    for _ in 0..reps {
        query.push(
            time(|| {
                let (tree, base, _) = window(
                    &mut parser,
                    &source,
                    &starts,
                    target,
                    view.end,
                    WindowRule::GROW,
                );
                colouring.rows(&tree, &source, base, &starts, view.clone(), &mut cursor)
            })
            .1,
        );
        generated_times.push(
            time(|| {
                let (tree, base, _) = window(
                    &mut parser,
                    &source,
                    &starts,
                    target,
                    view.end,
                    WindowRule::GROW,
                );
                generated.rows(&tree, &source, base, &starts, view.clone())
            })
            .1,
        );
    }
    println!(
        "warm.partial_viewport query_ms={} generated_ms={}",
        median(query),
        median(generated_times)
    );
}

/// C635: the cost of each approximate chunk the viewer colours from a
/// window parse, for the chunks of `PERE_TS_SPIKE_LINE`'s viewport (`VIEW_ROWS`
/// rows) of `PERE_TS_SPIKE_FILE`: window lines, parse and rows, medians of
/// `PERE_TS_SPIKE_REPS` fresh highlighters.
#[test]
#[ignore = "C635 measurement; run in release"]
fn c635_approximate_chunks() {
    let (path, source, starts, target) = fixture();
    let chunk = super::super::CHUNK;
    let first = target / chunk;
    let last = (target + VIEW_ROWS - 1).min(starts.len() - 1) / chunk;
    for index in first..=last {
        let lines = index * chunk..((index + 1) * chunk).min(starts.len());
        let mut parser = rust_parser();
        let (window, parse) = time(|| {
            partial(
                &mut parser,
                &source,
                &starts,
                lines.start,
                lines.end,
                WindowRule::GROW,
            )
            .expect("window parses")
        });
        let samples: Vec<Duration> = (0..reps())
            .map(|_| {
                let mut highlighter = super::TreeHighlighter::new(
                    &source,
                    None,
                    crate::mode::mode_for(&path)
                        .highlight()
                        .tree_sitter()
                        .unwrap(),
                    Default::default(),
                    true,
                );
                time(|| highlighter.rows(index, true).unwrap()).1
            })
            .collect();
        println!(
            "c635 chunk={index} lines={}..{} window={}..{} window_lines={} parse_ms={} chunk_ms={}",
            lines.start + 1,
            lines.end,
            window.lines.start + 1,
            window.lines.end,
            window.lines.len(),
            ms(parse),
            ms(median(samples))
        );
    }
}

/// C636: the one parse a tree-sitter view makes against the outline parse and
/// syntect pass it replaces, for each file of `PERE_TS_SPIKE_PARSE_FILES` (separated by
/// `:`; default the deep-open fixtures and `src/tui.rs`): times are medians
/// of `PERE_TS_SPIKE_REPS` runs, heap figures from the C allocator.
#[test]
#[ignore = "C636 measurement; run in release"]
fn c636_one_parse() {
    let files: Vec<PathBuf> = std::env::var("PERE_TS_SPIKE_PARSE_FILES").map_or_else(
        |_| {
            let dir = crate::test_fixtures::deep_open_dir();
            let mut files: Vec<PathBuf> = ["mode.rs", "big.rs", "huge.rs"]
                .iter()
                .map(|name| dir.join(name))
                .collect();
            files.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/tui.rs"));
            files
        },
        |list| list.split(':').map(PathBuf::from).collect(),
    );
    let assets = Assets::load();
    let permit = crate::worker::WorkerPermit::for_test();
    let chunk = super::super::CHUNK;
    for path in files {
        let source = std::fs::read(&path).expect("fixture reads");
        let mode = crate::mode::mode_for(&path);
        let colour = mode
            .highlight()
            .tree_sitter()
            .expect("a tree-sitter source");
        let starts = crate::resource::line_starts(&source);
        let chunks = starts.len().div_ceil(chunk);
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        // Candidate: the parse, its outline walk and runs, and the drop.
        let mut parser = rust_parser();
        let base = c_heap();
        let (tree, parse) = time(|| parser.parse(&source, None).expect("parse"));
        let tree_bytes = c_heap().saturating_sub(base);
        let (_, walk) = time(|| crate::source_outline::parse_tree(mode, tree.root_node(), &source));
        let (runs, build) = time(|| {
            super::ColourRuns::build(colour, &tree, &source, &starts, chunk, &mut || false)
                .expect("runs")
        });
        let (_, dropped) = time(|| drop(tree));
        let whole: Vec<Duration> = (0..reps())
            .map(|_| {
                time(|| {
                    super::parse_whole(
                        colour,
                        mode,
                        &source,
                        &starts,
                        Some(&mut |_| {}),
                        &mut |_| {},
                        &permit,
                    )
                    .unwrap()
                })
                .1
            })
            .collect();
        let mut rows = super::TreeHighlighter::new(&source, None, colour, Default::default(), true);
        rows.install(Some(std::sync::Arc::new(runs)));
        let (_, all_rows) = time(|| {
            for index in 0..chunks {
                drop(rows.rows(index, true).unwrap());
            }
        });
        let runs_bytes = match &rows.whole {
            super::Whole::Ready(runs) => runs.heap_bytes(),
            _ => 0,
        };
        println!(
            "c636 file={name} bytes={} lines={} candidate.parse_ms={} candidate.tree_bytes={tree_bytes} \
             candidate.outline_walk_ms={} candidate.runs_ms={} candidate.drop_ms={} \
             candidate.parse_whole_ms={} candidate.runs_bytes={runs_bytes} candidate.all_rows_ms={}",
            source.len(),
            starts.len(),
            ms(parse),
            ms(walk),
            ms(build),
            ms(dropped),
            ms(median(whole)),
            ms(all_rows),
        );
        // Control: the outline parse and syntect's pass over every chunk.
        let outline: Vec<Duration> = (0..reps().min(3))
            .map(|_| time(|| crate::source_outline::parse(mode, &source).unwrap()).1)
            .collect();
        let base = c_heap();
        let mut highlighter = assets
            .highlighter(&source, &path, None, None)
            .expect("highlighter");
        let (_, syntect) = time(|| {
            for index in 0..highlighter.chunk_count() {
                drop(highlighter.highlight(index, true, true).expect("chunk"));
            }
        });
        let syntect_bytes = c_heap().saturating_sub(base);
        println!(
            "c636 file={name} control.outline_ms={} control.syntect_pass_ms={} \
             control.syntect_state_bytes={syntect_bytes}",
            ms(median(outline)),
            ms(syntect),
        );
    }
}

/// C636: what bat's assets cost cold, split into the theme set and default
/// theme a tree-sitter view needs and the syntax set and file-type mappings
/// it does not. Run the test binary once per sample: each piece is cold
/// only once per process.
#[test]
#[ignore = "C636 measurement; run in release, one process per sample"]
fn c636_asset_split() {
    let (assets, wrapper) = time(bat::assets::HighlightingAssets::from_binary);
    let (_, theme) = time(|| assets.get_theme("").clone());
    let (_, syntax_set) = time(|| assets.get_syntax_set().expect("syntax set").clone());
    let (_, mapping) = time(|| {
        assets
            .get_syntax_for_path(
                std::path::Path::new("/tmp/x.rs"),
                &bat::SyntaxMapping::default(),
            )
            .is_ok()
    });
    println!(
        "c636 assets.wrapper_ms={} assets.default_theme_ms={} assets.syntax_set_ms={} assets.mapping_ms={}",
        ms(wrapper),
        ms(theme),
        ms(syntax_set),
        ms(mapping)
    );
}
