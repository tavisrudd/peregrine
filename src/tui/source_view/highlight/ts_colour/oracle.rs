//! Test-only: each generated matcher's rows against its full `Query`.
//!
//! The generated matcher must colour every row exactly as tree-sitter's
//! compiled query does: whole files as capture sets and rows, sampled
//! viewports over the whole tree, and viewports of window parses under every
//! window rule (so trees with errors too). Each generated grammar needs its
//! own sources here before its matcher ships.

use std::{collections::BTreeSet, ops::Range, path::PathBuf};

use syntect::highlighting::Theme;
use tree_sitter::{Parser, Query, QueryCursor, StreamingIterator, Tree};

use super::{ColourRuns, LOOKBACK, Palette, WindowRule, partial};
use crate::faces::SyntaxFaces;
use crate::ts_highlight::generator::{
    GENERATED, Generated, RUST_FIXTURE, capture_diff, generated_captures, query_captures,
    split_patterns,
};
use pere_syntax::ts_highlight::TreeSitterColour;

/// Rows in a sampled viewport.
pub(crate) const VIEW_ROWS: usize = 30;

/// One language's compiled highlight query and the style of each capture.
pub(crate) struct Colouring {
    pub(crate) query: Query,
    palette: Palette,
}

impl Colouring {
    /// The full query of a generated matcher, compiled.
    pub(crate) fn new(generated: &Generated, theme: &Theme) -> Self {
        Self::with_query(&generated.language(), &(generated.query)(), theme)
    }

    pub(crate) fn with_query(language: &tree_sitter::Language, query: &str, theme: &Theme) -> Self {
        let query = Query::new(language, query).expect("query compiles");
        let palette = Palette::new(query.capture_names(), theme, SyntaxFaces::default());
        Self { query, palette }
    }

    /// Bat-format rows for `lines` of `source`, coloured from `tree` by the
    /// compiled query; see [`Palette::write_rows`] for `base`.
    pub(crate) fn rows(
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

/// A generated matcher with its capture styles.
pub(crate) struct GeneratedRows {
    colour: &'static TreeSitterColour,
    palette: Palette,
}

impl GeneratedRows {
    pub(crate) fn new(colour: &'static TreeSitterColour, theme: &Theme) -> Self {
        Self {
            colour,
            palette: Palette::new(colour.capture_names, theme, SyntaxFaces::default()),
        }
    }

    /// The generated twin of [`Colouring::rows`].
    pub(crate) fn rows(
        &self,
        tree: &Tree,
        source: &[u8],
        base: usize,
        starts: &[usize],
        lines: Range<usize>,
    ) -> Vec<String> {
        self.palette
            .rows(source, base, starts, lines, |range, emit| {
                self.colour.captures(
                    tree.root_node(),
                    &source[base..],
                    range,
                    &mut |node, pattern, capture| emit(node.byte_range(), pattern, capture),
                )
            })
    }
}

impl GeneratedRows {
    /// Every row of `source`, a chunk at a time from the runs
    /// [`ColourRuns::build`] makes of `tree`, its whole parse, as the
    /// source view makes its exact rows.
    pub(crate) fn rows_from_runs(
        &self,
        tree: &Tree,
        source: &[u8],
        starts: &[usize],
    ) -> Vec<String> {
        let chunk = crate::tui::source_view::CHUNK;
        let runs = ColourRuns::build(self.colour, tree, source, starts, chunk, &mut || false)
            .expect("not cancelled");
        let mut rows = Vec::with_capacity(starts.len());
        for index in 0..starts.len().div_ceil(chunk) {
            let lines = index * chunk..((index + 1) * chunk).min(starts.len());
            self.palette.write_runs(
                source,
                starts,
                lines,
                runs.chunk(index),
                &mut Vec::new(),
                |_, regions, _| rows.push(super::super::bat_row(regions)),
            );
        }
        rows
    }
}

/// A parser for a generated matcher's grammar.
pub(crate) fn parser(generated: &Generated) -> Parser {
    let mut parser = Parser::new();
    parser
        .set_language(&generated.language())
        .expect("grammar loads");
    parser
}

/// Sources in the normal suite for `module`, and the patterns none of them
/// makes. Rust: the fixture, two of the repository's sources, and windows
/// opened inside a block comment and a raw string; the crate's all-caps
/// constant pattern, whose regex ends in a stray quote, cannot match.
fn quick_sources(module: &str) -> (Vec<(String, Vec<u8>)>, &'static [usize]) {
    if module == "python" {
        let fixture = r#"@decorator
class Café:
    @classmethod
    async def build(cls, value: int) -> str:
        CONSTANT = None
        ordinary = len(value)
        len = "shadow"
        number = 42.5
        flag = True and False
        text = f"value {ordinary!r}\n"
        cls.member(value)
        return str(text)  # comment
broken = (
"#;
        let multiline = format!(
            "{}\ntext = \"\"\"\n{}\"\"\"\n{}",
            "def before():\n    return 1\n".repeat(20),
            "def fake():\n    return f'{len(value)}'\n".repeat(75),
            "def after():\n    return len('ok')\n".repeat(20),
        );
        return (
            vec![
                ("Python fixture".to_owned(), fixture.as_bytes().to_vec()),
                ("Python multiline".to_owned(), multiline.into_bytes()),
            ],
            &[],
        );
    }
    if module == "go" {
        let fixture = r#"package main

import (
	"fmt"
	"strings"
)

// Récepteur counts things.
type Récepteur struct {
	nombre int
	names  []string
}

const (
	first = iota
	second
)

/* a block
   comment */
func (r *Récepteur) Método(prefix string) (int, error) {
	len := 3
	total := len + r.nombre*2
	var ok bool = true && !false
	var builder strings.Builder
	builder.WriteString(prefix)
	if r == nil || total >= 10 {
		return 0, fmt.Errorf("bad\t%d\n", total)
	}
	values := make([]string, 0, cap(r.names))
	values = append(values, strings.ToUpper(prefix), `raw\n`)
	ch := make(chan rune, 1)
	ch <- 'é'
	go func() { defer close(ch) }()
	for i, v := range values {
		switch {
		case i > 1:
			fallthrough
		default:
			total += len(v)
		}
	}
	f, c := 1.5e3, 2i
	_ = map[string]interface{}{"f": f, "c": c, "ok": ok}
	r.Método(prefix)
	return total, nil
}

func broken(
"#;
        let multiline = format!(
            "package main\n{}\nvar text = `\n{}`\n{}",
            "func before() int {\n\treturn 1\n}\n".repeat(20),
            "func fake() int {\n\treturn len(\"x\")\n}\n".repeat(75),
            "func after() int {\n\treturn len(\"ok\")\n}\n".repeat(20),
        );
        return (
            vec![
                ("Go fixture".to_owned(), fixture.as_bytes().to_vec()),
                ("Go multiline".to_owned(), multiline.into_bytes()),
            ],
            &[],
        );
    }
    assert_eq!(
        module, "rust",
        "the {module} matcher needs its own row oracle sources"
    );
    let mut sources = vec![("fixture".to_owned(), RUST_FIXTURE.as_bytes().to_vec())];
    for file in ["crates/pere-core/src/faces.rs", "src/xref/locals.rs"] {
        let (_, text) = crate::test_fixtures::sources()
            .iter()
            .find(|(path, _)| *path == file)
            .expect("source is in the checkout");
        sources.push((file.to_owned(), text.as_bytes().to_vec()));
    }
    let code = |name: &str, count: usize| -> String {
        (0..count)
            .map(|i| format!("fn {name}_{i}(value: u32) -> u32 {{\n    let text = \"s{i}\";\n    value + {i} // note\n}}\n"))
            .collect()
    };
    sources.push((
        "block comment".to_owned(),
        format!(
            "{}/*\n{}*/\n{}",
            code("head", 20),
            code("fake", 75),
            code("after", 20)
        )
        .into_bytes(),
    ));
    sources.push((
        "raw string".to_owned(),
        format!(
            "{}const DOC: &str = r#\"\n{}\"#;\n{}",
            code("head", 20),
            code("fake", 75),
            code("after", 20)
        )
        .into_bytes(),
    ));
    (sources, &[18])
}

/// The generated matcher's captures and rows equal the full query's on
/// `sources`, sampled every `step` lines. Returns the patterns `Query`
/// matched.
fn oracle(
    generated: &Generated,
    sources: &[(String, Vec<u8>)],
    step: usize,
    theme: &Theme,
) -> BTreeSet<u32> {
    let colouring = Colouring::new(generated, theme);
    let rows = GeneratedRows::new(generated.colour, theme);
    let names = generated.colour.capture_names;
    let mut parser = parser(generated);
    let mut cursor = QueryCursor::new();
    let mut hit = BTreeSet::new();
    for (name, source) in sources {
        let starts = crate::resource::line_starts(source);
        let lines = starts.len();
        let tree = parser.parse(source, None).expect("parse");
        let expected = query_captures(&colouring.query, &tree, source);
        let actual = generated_captures(generated.colour, &tree, source);
        assert!(
            expected == actual,
            "{name}: whole-file captures differ:\n{}",
            capture_diff(names, source, &expected, &actual).join("\n")
        );
        hit.extend(expected.iter().map(|capture| capture.2));
        let whole = colouring.rows(&tree, source, 0, &starts, 0..lines, &mut cursor);
        assert_eq!(
            whole,
            rows.rows(&tree, source, 0, &starts, 0..lines),
            "{name}: whole-file rows"
        );
        assert_eq!(
            whole,
            rows.rows_from_runs(&tree, source, &starts),
            "{name}: rows from the whole parse's runs"
        );
        let targets: Vec<usize> = (0..lines.saturating_sub(VIEW_ROWS)).step_by(step).collect();
        let (mut viewports, mut differing) = (0, 0);
        for &target in &targets {
            let view = target..target + VIEW_ROWS;
            assert_eq!(
                colouring.rows(&tree, source, 0, &starts, view.clone(), &mut cursor),
                rows.rows(&tree, source, 0, &starts, view.clone()),
                "{name}: whole-tree viewport at line {}",
                target + 1
            );
            for rule in [WindowRule::INDENT, WindowRule::ITEM, WindowRule::GROW] {
                if target < LOOKBACK && rule != WindowRule::GROW {
                    continue;
                }
                let window = partial(&mut parser, source, &starts, target, view.end, rule)
                    .expect("window parses");
                let expected = colouring.rows(
                    &window.tree,
                    source,
                    window.base,
                    &starts,
                    view.clone(),
                    &mut cursor,
                );
                let actual = rows.rows(&window.tree, source, window.base, &starts, view.clone());
                viewports += 1;
                differing += usize::from(expected != whole[view.clone()]);
                assert_eq!(
                    expected,
                    actual,
                    "{name}: {rule:?} window viewport at line {}",
                    target + 1
                );
            }
        }
        if std::env::var_os("PERE_ORACLE_SHOW").is_some() {
            println!(
                "oracle file={name} lines={lines} captures={} viewports={viewports} \
                 window_rows_unlike_whole_parse={differing}",
                expected.len()
            );
        }
    }
    hit
}

/// Rows and captures of every generated matcher equal its full query's on
/// its quick sources, and the sources exercise every pattern but the known
/// unmatchable ones.
#[cfg_attr(
    pere_embed_test_corpus,
    ignore = "source scans require the build checkout"
)]
#[test]
fn generated_rows_match_query() {
    let assets = super::super::Assets::load();
    let theme = assets.theme(None);
    for generated in GENERATED {
        let (sources, never_matched) = quick_sources(generated.module);
        let hit = oracle(generated, &sources, 41, theme);
        let missed: Vec<usize> = (0..generated.pattern_count)
            .filter(|pattern| !hit.contains(&(*pattern as u32)))
            .collect();
        let query = (generated.query)();
        let patterns = split_patterns(&query);
        assert_eq!(
            missed,
            never_matched,
            "{}: patterns no source matched: {:#?}",
            generated.module,
            missed
                .iter()
                .map(|index| patterns[*index])
                .collect::<Vec<_>>()
        );
    }
}

/// The oracle over the C631 and C633 files: the three deep-open fixtures
/// (`crate::test_fixtures::deep_open_dir`) and five
/// repository sources, every 41 lines (`PERE_ORACLE_STEP`).
#[test]
#[ignore = "oracle over large files; run in release"]
fn generated_rows_match_query_sweep() {
    let dir = crate::test_fixtures::deep_open_dir();
    let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let mut files: Vec<PathBuf> = ["mode.rs", "big.rs", "huge.rs"]
        .iter()
        .map(|name| dir.join(name))
        .collect();
    files.extend(
        [
            "src/tui.rs",
            "src/render.rs",
            "crates/pere-core/src/faces.rs",
            "src/source_outline.rs",
            "src/xref/locals.rs",
        ]
        .iter()
        .map(|name| repo.join(name)),
    );
    let step = std::env::var("PERE_ORACLE_STEP")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(41);
    let generated = crate::ts_highlight::generator::generated("rust");
    let (mut sources, _) = quick_sources(generated.module);
    sources.extend(files.iter().map(|path| {
        (
            path.display().to_string(),
            std::fs::read(path).unwrap_or_else(|error| panic!("{}: {error}", path.display())),
        )
    }));
    let assets = super::super::Assets::load();
    let hit = oracle(generated, &sources, step, assets.theme(None));
    println!(
        "oracle sources={} patterns_hit={}",
        sources.len(),
        hit.len()
    );
}
