use super::conversion::{Facts, Joined, Policy};
use std::sync::Arc;

/// The viewer's render input over `document`'s `source` with drawers hidden
/// and its literal spans marked, in `layout`.
pub(super) fn document_input<'a>(
    source: &'a str,
    document: &'a crate::document::OutlineDocument,
    layout: super::ParagraphLayout,
    width: usize,
    color: bool,
    folded: &'a crate::folds::Folds,
) -> super::RenderInput<'a> {
    super::RenderInput {
        theme: crate::faces::current(),
        source,
        width,
        color,
        folded,
        show_drawers: false,
        highlight_source_blocks: false,
        layout,
        literals: document.literals().view(0..source.len()),
        todo: None,
        meta: None,
    }
}

/// Asserts that a render bounded to `limit` rows produced exactly `limit`
/// rows, each the same text as the corresponding row of the full render.
pub(super) fn assert_budget_prefix(bounded: &[String], full: &[String], limit: usize) {
    assert_eq!(bounded.len(), limit);
    assert_eq!(
        bounded
            .iter()
            .map(|row| pere_text::strip_ansi(row))
            .collect::<Vec<_>>(),
        full.iter()
            .take(limit)
            .map(|row| pere_text::strip_ansi(row))
            .collect::<Vec<_>>(),
    );
}

/// A conversion buffer at `base` with empty facts and the plain terminal
/// policy (theme 0, no colour, no markers).
pub(super) fn joined_at(base: usize) -> Joined {
    joined_with(Some(Arc::new(Facts::default())), base, 0, false, false)
}

/// A conversion buffer at `base` over `facts` with the given policy fields.
pub(super) fn joined_with(
    facts: Option<Arc<Facts>>,
    base: usize,
    theme: u64,
    color: bool,
    markers: bool,
) -> Joined {
    let mut joined = Joined::default();
    joined.configure(
        facts,
        base,
        Policy {
            theme,
            plain: false,
            color,
            markers,
        },
    );
    joined
}

#[test]
fn outline_rows_share_renderer_literals_width_and_id_style() {
    use super::{Decorations, KeywordMarkers, OutlineRow, TodoKeywords, outline_rows};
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
    let plain = pere_text::strip_ansi(row);
    assert!(plain.contains("*x*"), "{plain:?}");
    assert!(plain.ends_with("  [node]"), "{plain:?}");
}

/// A title cut leaves keyword, priority and tags in the row, drops the
/// literal spans inside the cut and moves those after it with the text.
#[test]
fn outline_rows_leave_out_the_title_cut() {
    use super::{Decorations, KeywordMarkers, OutlineRow, TodoKeywords, outline_rows};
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
    let plain = pere_text::strip_ansi(&rows.lines[0]);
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
    std::assert_matches!(plain, Cow::Borrowed(_));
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
        ("LATE", Some(false)),
        ("INDENTED", None),
        ("NEXT(n)", None),
    ] {
        assert_eq!(keywords.kind(word), kind, "{word}");
    }
    let (active, done) = keywords.parse_lists();
    assert_eq!(
        active,
        [
            "TODO", "STARTED", "WAITING", "NEXT", "WAIT", "OPEN", "BUG", "LATE"
        ]
    );
    assert_eq!(done, ["DONE", "CANCELLED", "FIXED", "SHUT", "CLOSED"]);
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
        super::prettify_list_bullet(
            faces::current(),
            &mut text,
            color,
            &[("- ", "–")],
            &mut runs,
        );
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
use super::{Decorations, HeadingDisplay, RenderInput, render_reference};
use crate::document::OrgCapabilities as _;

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
                faces::current(),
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
            faces::current(),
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
    super::color_dates_into::<true>(faces::current(), text, "", &mut out, 0, &mut runs);
    let expected = out.clone();
    let ((), allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..16 {
            out.clear();
            runs.clear();
            super::color_dates_into::<true>(faces::current(), text, "", &mut out, 0, &mut runs);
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
    assert_eq!(url("https://é."), Some("https://é"));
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
            super::Markup::new(faces::current(), &[], &[], &[]),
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
        assert!(
            runs.iter()
                .any(|run| run.kind == super::provenance::Kind::Hidden
                    && run.source == (base + 2..base + 5))
        );
        let (literal, _) = super::org_text_with_display_math_mapped::<true>(
            line,
            base,
            false,
            super::Markup::new(faces::current(), &[], &[], &[]),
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
    ParagraphLayout, render, render_document, render_view, render_view_with_layout, visible_width,
};
use crate::document::LiteralView;
use crate::faces;
use crate::folds::{Fold, Folds};
use crate::mode::{MARKDOWN_MODE, ORG_MODE};
use crate::paths::{display_home_path, display_path};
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
fn todo_declarations_exclude_closed_blocks_and_respect_empty_done_side() {
    use super::KeywordMarkers;
    let display = HeadingDisplay {
        keyword_markers: KeywordMarkers::Replace,
        ..HeadingDisplay::default()
    };
    let source = ":PROPERTIES:\n#+TODO: DRAWER | ENDDRAWER\n:END:\n#+begin_src org\n#+TODO: SOURCE | ENDSOURCE\n#+end_src\n#+begin_example\n#+TODO: EXAMPLE | ENDEXAMPLE\n#+end_example\n* DRAWER title\n* SOURCE title\n* EXAMPLE title\n* LATER earlier\n#+TODO: LATER | DONE\n#+TODO: OPEN WAIT |\n* OPEN one\n* WAIT two\n#+TODO: FIRST LAST\n* LAST three\n";
    let facts = crate::document::structure::SourceFacts::build_with_literals(
        source,
        LiteralView::NONE,
        None,
    )
    .unwrap();
    for (heading, title) in
        facts
            .headings
            .iter()
            .zip(["DRAWER title", "SOURCE title", "EXAMPLE title"])
    {
        assert_eq!(heading.title, title);
        assert_eq!(heading.keyword, None);
    }
    assert_eq!(facts.headings[3].keyword.as_deref(), Some("LATER"));
    assert_eq!(facts.headings[3].title, "earlier");
    let rows = render_headings(source, display);
    for expected in [
        "{1} DRAWER title",
        "{1} SOURCE title",
        "{1} EXAMPLE title",
        "{1} ☐ earlier",
        "{1} ☐ one",
        "{1} ☐ two",
        "{1} ☑ three",
    ] {
        assert!(rows.contains(&super::with_bullets(expected)), "{rows:?}");
    }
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
fn corpus_project(markdown: &[(&str, Vec<u8>)]) -> crate::test_fixtures::FixtureDir {
    let mut files = vec![(".git/HEAD", b"".as_slice())];
    files.extend(
        markdown
            .iter()
            .map(|(path, bytes)| (*path, bytes.as_slice())),
    );
    for file in crate::test_fixtures::org_files() {
        files.push(file);
    }
    crate::test_fixtures::FixtureDir::new(&files)
}

fn corpus_files<'a>(
    markdown: &'a [(&'static str, Vec<u8>)],
) -> impl Iterator<Item = (&'a str, &'a [u8])> + 'a {
    markdown
        .iter()
        .map(|(path, bytes)| (*path, bytes.as_slice()))
        .chain(
            crate::test_fixtures::org_files()
                .map(|(path, bytes)| -> (&'a str, &'a [u8]) { (path, bytes) }),
        )
}

/// `--plain` text of `source` read as the file `path`.
fn plain_print(source: &str, path: impl AsRef<Path>, width: usize) -> String {
    use super::Decorations;
    let path = path.as_ref();
    let mode = crate::mode::mode_for(path);
    let document = crate::document::OutlineDocument::from_source(mode, source, path);
    mode.render_preview(&document, width, false, Decorations::Plain)
}

#[cfg_attr(
    pere_embed_test_corpus,
    ignore = "source scans require the build checkout"
)]
#[test]
fn plain_print_has_none_of_the_terminal_decorations() {
    let markdown = [
        crate::test_fixtures::checkout_fixture("README.md"),
        crate::test_fixtures::checkout_fixture("AGENTS.md"),
        crate::test_fixtures::checkout_fixture("crates/pere-render/README.md"),
        crate::test_fixtures::checkout_fixture("docs/performance-review-2026-09-26.md"),
        crate::test_fixtures::checkout_fixture("docs/viewport-performance-2026-09-26.md"),
        crate::test_fixtures::checkout_fixture("examples/markdown/literals.md"),
        crate::test_fixtures::checkout_fixture("notes/file-picker-regression-2026-09-28.md"),
    ];
    let project = corpus_project(&markdown);
    let mut checked = 0;
    for (path, bytes) in corpus_files(&markdown) {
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
    assert!(shown.starts_with("* TODO One  :tag:\n"), "{shown}");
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
    if !cfg!(pere_embed_test_corpus) {
        let (_, bytes) = crate::test_fixtures::checkout_fixture("AGENTS.md");
        let agents = plain_print(std::str::from_utf8(&bytes).unwrap(), "AGENTS.md", 100);
        assert!(
            agents.contains("\n#+begin_src sh\ncargo fmt --check\n"),
            "{agents}"
        );
    }
}

/// The `--plain` rows of an Org `source`.
fn plain_org_rows(source: &str) -> super::RenderOutput {
    use super::Decorations;
    let layout = super::ParagraphLayout::for_mode(&ORG_MODE).with_decorations(Decorations::Plain);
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

#[cfg_attr(
    pere_embed_test_corpus,
    ignore = "source scans require the build checkout"
)]
#[test]
fn plain_print_ignores_width_when_tables_fit_the_structural_floor() {
    let markdown = [
        crate::test_fixtures::checkout_fixture("README.md"),
        crate::test_fixtures::checkout_fixture("AGENTS.md"),
        crate::test_fixtures::checkout_fixture("docs/performance-review-2026-09-26.md"),
    ];
    let project = corpus_project(&markdown);
    for (path, bytes) in corpus_files(&markdown) {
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
            fence.toggle();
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

#[cfg_attr(
    pere_embed_test_corpus,
    ignore = "source scans require the build checkout"
)]
#[test]
fn plain_keeps_every_markdown_escape_of_the_corpus() {
    use crate::document::Escapes;
    let markdown = [
        crate::test_fixtures::checkout_fixture("README.md"),
        crate::test_fixtures::checkout_fixture("AGENTS.md"),
        crate::test_fixtures::checkout_fixture("crates/pere-render/README.md"),
        crate::test_fixtures::checkout_fixture("docs/performance-review-2026-09-26.md"),
        crate::test_fixtures::checkout_fixture("docs/viewport-performance-2026-09-26.md"),
        crate::test_fixtures::checkout_fixture("examples/commits/commits.md"),
        crate::test_fixtures::checkout_fixture("examples/markdown/literals.md"),
        crate::test_fixtures::checkout_fixture("notes/file-picker-regression-2026-09-28.md"),
        crate::test_fixtures::checkout_fixture("tests/corpus/agents-guide.md"),
    ];
    let mut total = 0;
    for (path, bytes) in markdown {
        let source = std::str::from_utf8(&bytes).unwrap();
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
    assert!(
        rows.iter()
            .all(|row| visible_width(row) == visible_width(rows[0]))
    );
    assert!(rows[2].starts_with("| x    | word word"), "{shown}");
    assert!(rows[1].starts_with("|------+-"), "{shown}");
}

#[test]
fn plain_center_blocks_drop_the_centring_and_latex_stays_unicode() {
    let source = "* H\n#+begin_center\nMiddle text\n| a | bb |\n|---+----|\n| c | d |\n#+end_center\n\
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
    if let Some(root) = std::env::var_os("PERE_RENDER_TEST_CORPUS_ROOT") {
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

/// The corpus lines outside blocks and drawers, each with its lowercase
/// trimmed text: the lines plain prints as prose.
fn plain_corpus_prose_lines(source: &str) -> impl Iterator<Item = (&str, String)> {
    let mut in_block = false;
    let mut in_drawer = false;
    plain_corpus_lines(source).filter_map(move |line| {
        let trimmed = line.trim_start().to_ascii_lowercase();
        if trimmed.starts_with("#+begin_") {
            in_block = true;
        } else if trimmed.starts_with("#+end_") {
            in_block = false;
        } else if trimmed == ":end:" {
            in_drawer = false;
        } else if trimmed.starts_with(':') && trimmed.ends_with(':') && !trimmed.contains(' ') {
            in_drawer = true;
        }
        (!in_block && !in_drawer).then_some((line, trimmed))
    })
}

#[test]
fn plain_keeps_every_link_target_and_anchor_of_the_repository_files() {
    let mut links = 0;
    for_plain_org_corpus(|path, source| {
        let shown = plain_org_rows(source).text;
        for (line, trimmed) in plain_corpus_prose_lines(source) {
            // Text in a drawer, a block, a hidden subtree or in code markup
            // is not shown as an object.
            if line.contains(['=', '~', '`', '\\']) || trimmed.starts_with('#') {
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
        for (line, trimmed) in plain_corpus_prose_lines(source) {
            if trimmed.starts_with(['#', '|', '*', ':'])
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
    let plain: Vec<String> = view.text.lines().map(pere_text::strip_ansi).collect();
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
    assert_eq!(super::expand_tabs("ab\tc"), "ab  c");
    assert_eq!(
        super::expand_tabs("\x1b[1mab\x1b[0m\tc"),
        "\x1b[1mab\x1b[0m  c"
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
    assert_eq!(visible_width("A⌚\u{fe0e}xZ"), 5);
    let mut scan = super::words("a\u{3000}b");
    assert_eq!(scan.next().unwrap().text, "a");
    assert_eq!(scan.next().unwrap().text, "b");
    assert!(scan.next().is_none());
    assert_eq!(scan.columns, visible_width("a\u{3000}b"));
    assert_eq!(scan.columns, 4);
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..100 {
            std::hint::black_box(visible_width("A⌚\u{fe0e}xZ"));
        }
    });
    assert_eq!(allocations, 0);
    assert_eq!(visible_width("a\tb"), 5);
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
    let source = "* COMMENT λ buffer local variables\n# Local Variables:\n# org-babel-python-command: python3\n# End:\n";
    let preview = render_view(source, 80, true, &Folds::new(), true).text;
    assert!(preview.contains("\x1b[38;2;96;101;111mCOMMENT"));
    assert!(preview.contains("λ buffer local variables"));
    assert!(preview.contains("\x1b[38;2;96;101;111m  # Local Variables:"));
    assert!(preview.contains("\x1b[38;2;96;101;111m  # End:"));
}

#[test]
fn comment_subtree_is_hidden_until_drawers_are_shown() {
    let source = "* COMMENT private note\nSecret.\n** Child\nAlso secret.\n* Visible\nPublic.\n";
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

    faces::activate(&[]);
    let snapshot = faces::current();
    let expected = log.keyword_face_in("ERROR", snapshot);
    let (file, problems) =
        crate::tui::theme::parse_faces_file("[themes.b]\nlog-error = { fg = \"#00ff00\" }\n");
    assert!(problems.is_empty(), "{problems:?}");
    faces::activate(&[&file.themes["b"]]);
    assert_ne!(log.keyword_face("ERROR"), expected);
    assert_eq!(log.keyword_face_in("ERROR", snapshot), expected);
    faces::activate(&[]);
}

#[test]
fn printed_document_is_the_rendered_body_without_a_path_line() {
    let preview = render_document(
        "* COMMENT org config\n* Links\n",
        LiteralView::NONE,
        ParagraphLayout::for_mode(&ORG_MODE),
        80,
        false,
    );
    assert!(!preview.contains("dentatle.org"), "{preview}");
    assert!(!preview.starts_with('\n'), "{preview}");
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
    let level_1 = crate::faces::level(1);
    let level_2 = crate::faces::level(2);
    assert!(preview.contains(&format!(
        "{}{bullet}\x1b[0m{} ",
        level_1.ansi,
        level_1.ansi,
        bullet = super::heading_bullet(1, super::Decorations::default())
    )));
    assert!(preview.contains(&format!("{}TODO", crate::faces::ORG_TODO.ansi)));
    assert!(preview.contains(&format!("{}A link", crate::faces::LINK.ansi)));
    assert!(preview.contains(&format!(
        "{}*\x1b[0m{}{bullet}\x1b[0m{} ",
        crate::faces::ORG_HIDE.ansi,
        level_2.ansi,
        crate::faces::ORG_HEADLINE_DONE.ansi,
        bullet = super::heading_bullet(2, super::Decorations::default())
    )));
    assert!(preview.contains(&format!("{}DONE", crate::faces::ORG_DONE.ansi)));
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
fn printed_title_under_comment_meta_has_no_header_lines() {
    let source = "* COMMENT meta\n#+title: Visible document title\n* Body\nDetails.\n";
    let preview = render_document(
        source,
        LiteralView::NONE,
        ParagraphLayout::for_mode(&ORG_MODE),
        76,
        false,
    );
    assert!(!preview.contains("example.org"), "{preview}");
    assert!(
        !preview.starts_with("Visible document title\n"),
        "{preview}"
    );
    assert!(!preview.contains("COMMENT meta"));
}

#[test]
fn display_paths_replace_terminal_controls_in_file_names() {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("c-org-evil-name-{}-{nonce}", std::process::id()));
    fs::create_dir_all(root.join(".git")).unwrap();
    let evil = root.join("evil\x1b]2;PWNED\x07\r\u{009b}.org");
    fs::write(&evil, "* Heading\n").unwrap();
    assert_eq!(display_path(&evil), "evil?]2;PWNED???.org");
    let home_label = display_home_path(&evil);
    assert!(home_label.ends_with("evil?]2;PWNED???.org"));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn header_paths_are_project_relative_and_outside_paths_use_home() {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("c-org-path-test-{}-{nonce}", std::process::id()));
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
                theme: crate::faces::current(),
                source,
                width,
                color,
                folded: &folded,
                show_drawers: false,
                highlight_source_blocks: false,
                layout: ParagraphLayout::for_mode(&ORG_MODE),
                literals: LiteralView::NONE,
                todo: None,
                meta: None,
            };
            let mut view = super::RenderOutput::default();
            super::Renderer::default().render(&input, &mut view);
            assert_eq!(
                view.fallback.as_ref().unwrap().what,
                "multiline link description"
            );
            let reference = super::render_reference(&input);
            assert_eq!(view.text, reference.text);
            let plain = pere_text::strip_ansi(&view.text);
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
                assert!(
                    hits.iter().any(
                        |hit| hit.drawn.target_text(source) == "https://example.invalid/second"
                    )
                );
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
                theme: crate::faces::current(),
                source,
                width,
                color: false,
                folded: &folds,
                show_drawers: false,
                highlight_source_blocks: false,
                layout: ParagraphLayout::for_mode(&ORG_MODE),
                literals: LiteralView::NONE,
                todo: None,
                meta: None,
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
    let folds = Folds::new();
    let facts = std::sync::Arc::new(super::conversion::Facts::default());
    let mut cases = vec![
        ("First *marked* words and [[file:target][a long label]] across\na joined source line with 漢字 and more words.\n".to_owned(), None),
        ("| one long cell with *markup* and links | 42 |\n| another cell 漢字 and words | 7 |\n".to_owned(), None),
    ];
    cases.extend(HEADER_GLYPHS.into_iter().map(|glyph| {
        let label = glyph.repeat(12);
        (
            format!("#+begin_src {label}\nx\n#+end_src\n"),
            Some((glyph, label)),
        )
    }));
    for (source, label_case) in cases {
        let widths: &[usize] = if label_case.is_some() {
            &[8]
        } else {
            &[18, 54]
        };
        for &width in widths {
            let input = super::RenderInput {
                theme: crate::faces::current(),
                source: &source,
                width,
                color: label_case.is_none(),
                folded: &folds,
                show_drawers: false,
                highlight_source_blocks: false,
                layout: ParagraphLayout::for_mode(&ORG_MODE),
                literals: LiteralView::NONE,
                todo: None,
                meta: None,
            };
            let mut renderer = super::PositionRenderer::default();
            renderer.set_conversion_facts(facts.clone(), 20);
            let mut actual = super::RenderOutput::default();
            renderer.render(&input, &mut actual);
            let expected = super::render_reference_impl::<true>(&input);
            assert_eq!(actual.text, expected.text);
            assert_eq!(actual.provenance, expected.provenance);
            if let Some((glyph, label)) = &label_case {
                assert!(actual.fallback.is_none());
                for output in [&actual, &expected] {
                    let header = output.text.lines().find(|row| row.contains('╭')).unwrap();
                    let shown = assert_glyph_header(header, glyph, label);
                    assert!(!shown.is_empty());
                    let rendered_start = output.text.find(shown).unwrap();
                    let source_start = source.find(label).unwrap();
                    for offset in 0..shown.len() {
                        assert!(
                            output.provenance.iter().any(|run| run.kind
                                == super::provenance::Kind::Copied
                                && run.rendered.contains(&(rendered_start + offset))
                                && run.source_slice(
                                    rendered_start + offset..rendered_start + offset + 1
                                ) == (source_start + offset..source_start + offset + 1)),
                            "missing proof for {glyph:?} at {offset}"
                        );
                    }
                    let clipped = source_start + shown.len()..source_start + label.len();
                    assert!(
                        output.provenance.iter().all(|run| !run.kind.has_source()
                            || run.source.end <= clipped.start
                            || run.source.start >= clipped.end),
                        "clipped label has proof: {:?}",
                        output.provenance
                    );
                }
            }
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
                            theme: crate::faces::current(),
                            source,
                            width,
                            color,
                            folded: &folds,
                            show_drawers: drawers,
                            highlight_source_blocks: false,
                            layout,
                            literals: LiteralView::NONE,
                            todo: None,
                            meta: None,
                        };
                        let actual = super::render_reference_with_policy::<true, true>(
                            &input,
                            Some((std::sync::Arc::new(super::conversion::Facts::default()), 41)),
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
                            assert!(
                                actual
                                    .conversion_layout
                                    .replay_window(start..end, &mut replay),
                                "source {source:?}, row {row:?}, width {width}, plain {plain}, drawers {drawers}"
                            );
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
                        theme: crate::faces::current(),
                        source,
                        width,
                        color,
                        folded: &folds,
                        show_drawers: false,
                        highlight_source_blocks: true,
                        layout,
                        literals: LiteralView::NONE,
                        todo: None,
                        meta: None,
                    };
                    let actual = super::render_reference_with_policy::<true, true>(
                        &input,
                        Some((std::sync::Arc::new(super::conversion::Facts::default()), 41)),
                    );
                    let expected = super::render_reference_with_policy::<true, true>(&input, None);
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
        let plain = pere_text::strip_ansi(&colored.text);
        assert!(!plain.contains("[["));
        assert!(plain.contains("Reference"));
        assert!(plain.contains("inline_text"));
        assert!(plain.contains("漢字"));
        let chars = drawer_face_chars(&colored.text);
        let link_face = drawer_style(faces::LINK);
        assert!(
            chars
                .iter()
                .any(|(ch, style)| *ch == '漢' && *style == Some(link_face))
        );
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
                pere_text::strip_ansi(&actual.text),
                pere_text::strip_ansi(&expected.text)
            );
            assert_eq!(actual.drawn.len(), if color { 2 } else { 0 });
            assert!(
                actual
                    .drawn
                    .iter()
                    .all(|hit| hit.target_text(multiline) == "file:x")
            );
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
    let text = pere_text::strip_ansi(&view.text);
    assert!(text.contains("math x² second"), "{text}");
    assert_eq!(view.drawn.len(), 2);
    assert!(
        view.drawn
            .iter()
            .all(|hit| hit.target_text(source) == "file:x")
    );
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
    let text = pere_text::strip_ansi(&view.text);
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
        let text = pere_text::strip_ansi(&view.text);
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
        let text = pere_text::strip_ansi(&view.text);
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
                crate::org_scan::LineKind::Heading(heading) => Some((line.offset, heading.level)),
                _ => None,
            })
            .collect();
        let folds = Folds::to_depth(headings.iter().copied(), 3, crate::folds::DepthText::Hidden);
        for width in 12..=120 {
            for color in [false, true] {
                let input = document_input(
                    source,
                    &document,
                    ParagraphLayout::for_mode(mode),
                    width,
                    color,
                    &folds,
                );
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
                let plain = pere_text::strip_ansi(&actual.text);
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
    assert!(
        broken
            .text
            .lines()
            .skip(1)
            .all(|line| super::visible_width(line) <= 42)
    );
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
    assert!(
        broken
            .text
            .lines()
            .all(|line| super::visible_width(line) <= 48)
    );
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
    assert!(
        broken_view
            .text
            .lines()
            .all(|line| super::visible_width(line) <= 58)
    );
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
    assert!(lines.contains(&"  – item one text indented less than the item"));
    assert!(lines.contains(&"  – item two"));
    assert!(lines.contains(&"  plain paragraph"));
    assert!(lines.contains(&"  1. ordered short indent"));
    assert!(lines.contains(&"  – item three"));
    // A `*` at column 0 is a heading, not a bullet.
    assert!(lines.iter().any(|line| line.contains("Heading")));
    assert!(!view.text.contains("three Heading"));
    assert!(!view.text.contains("three indented"));
    assert!(view.text.contains("ordered short"));
}

#[test]
fn org_list_paragraphs_resume_after_boundaries() {
    let source = "* H\n- first\n short continuation\n- second\n\n  second paragraph one\n  second paragraph two\n- block\n  #+begin_example\n  inside\n  #+end_example\n  after block one\n  after block two\n- drawer\n  :NOTE:\n  inside\n  :END:\n  after drawer one\n  after drawer two\n- parent\n  - child\n  parent resume one\n  parent resume two\n";
    let view = render_org_at(source, 80);
    for expected in [
        "first short continuation",
        "second paragraph one second paragraph two",
        "after block one after block two",
        "after drawer one after drawer two",
        "parent resume one parent resume two",
    ] {
        assert!(
            view.text.contains(expected),
            "missing {expected}: {}",
            view.text
        );
    }
}

#[test]
fn org_list_tabs_follow_display_indentation() {
    let view = render_org_at(
        "* H\n- parent\n  - child\n\tchild continuation\n\t- nested\n\t  nested continuation\n",
        80,
    );
    assert!(
        view.text.contains("child child continuation"),
        "{}",
        view.text
    );
    assert!(
        view.text.contains("nested nested continuation"),
        "{}",
        view.text
    );
    assert!(view.text.contains("      – nested"), "{}", view.text);
}

#[test]
fn resumed_org_item_kinds_keep_text_column_indentation() {
    let source = "* H\n1. ordered\n\n   ordered first\n   ordered 界 end\n- term :: description\n\n  description first\n  description 界 end\n- [ ] checkbox\n\n  checkbox first\n  checkbox 界 end\n";
    let view = render_org_at(source, 80);
    for expected in [
        "     ordered first ordered 界 end",
        "    description first description 界 end",
        "    checkbox first checkbox 界 end",
    ] {
        assert!(
            view.text.lines().any(|line| line == expected),
            "{}",
            view.text
        );
    }
}

#[test]
fn org_list_reflow_keeps_item_boundaries() {
    let view = render_org_at(
        "* H\n10. parent\n  - child\n    child text\n parent text\n parent more\n- next\n  item text\n\n\n  outside one\n  outside two\n- final\n  #+begin_example\nnot item text\n  #+end_example\n  resumed one\n  resumed two\n",
        80,
    );
    assert!(view.text.contains("child child text"), "{}", view.text);
    assert!(
        view.text.contains("parent text parent more"),
        "{}",
        view.text
    );
    assert!(!view.text.contains("child text parent"), "{}", view.text);
    assert!(!view.text.contains("item text outside"), "{}", view.text);
    assert!(
        !view.text.contains("outside one outside two"),
        "{}",
        view.text
    );
    assert!(
        view.text.contains("resumed one resumed two"),
        "{}",
        view.text
    );
    assert!(!view.text.contains("final not item"), "{}", view.text);
    let after_drawer = render_org_at(
        "* H\n- parent\n  :NOTE:\n  inside\n  :END:\n\n\n  outside one\n  outside two\n",
        80,
    );
    assert!(
        !after_drawer.text.contains("outside one outside two"),
        "{}",
        after_drawer.text
    );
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
                let mut rows = super::WrapRows::with_theme(crate::faces::current());
                let mut out = String::new();
                rows.wrap_into::<false>(&mut out, &text, width, false, super::Hang::Marker, true);
                let plain = pere_text::strip_ansi(&out);
                assert!(
                    plain.lines().any(|row| row.contains(date)),
                    "{width}: {plain}"
                );
                assert!(plain.lines().all(|row| super::visible_width(row) <= width));
                let words: Vec<_> = super::words(&text).collect();
                assert!(
                    words
                        .iter()
                        .any(|word| pere_text::strip_ansi(word.text).contains(date))
                );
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
            let mut rows = super::WrapRows::with_theme(crate::faces::current());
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
                    theme: crate::faces::current(),
                    source: &source,
                    width,
                    color,
                    folded: &folds,
                    show_drawers: false,
                    highlight_source_blocks: false,
                    layout: ParagraphLayout::for_mode(&ORG_MODE).with_fill_column(width),
                    literals: LiteralView::NONE,
                    todo: None,
                    meta: None,
                };
                let mut view = super::RenderOutput::default();
                super::Renderer::default().render(&input, &mut view);
                let reference = super::render_reference(&input);
                assert_eq!(view.text, reference.text);
                assert_eq!(view.source_lines, reference.source_lines);
                let plain = pere_text::strip_ansi(&view.text);
                let row = plain
                    .lines()
                    .position(|row| row.contains(date))
                    .unwrap_or_else(|| panic!("{plain}"));
                assert_eq!(view.source_first_lines[row], Some(2), "{plain}");
                assert_eq!(view.source_lines[row], Some(3), "{plain}");
                if color && enclosure.starts_with("[[") {
                    view.index_rows();
                    assert!(view.links_on(row).iter().any(
                        |hit| hit.drawn.target_text(&source) == "https://example.invalid/date"
                    ));
                }
            }
        }
    }
}

#[test]
fn long_words_preserve_glyphs_and_fit_rows_in_both_renderers() {
    for glyph in ["❤️", "👨‍👩‍👧", "👍🏽", "e\u{301}"] {
        for width in [54, 100] {
            let word = glyph.repeat(120);
            let source = format!("{word}\n");
            for output in [
                render(&source, width, false),
                reference_text(&source, width),
            ] {
                let rows: Vec<_> = output.lines().filter(|row| !row.is_empty()).collect();
                assert!(
                    rows.iter().all(|row| visible_width(row) <= width),
                    "{output:?}"
                );
                assert_eq!(rows.concat(), word);
                assert!(
                    rows.iter().all(|row| row.len() % glyph.len() == 0),
                    "{output:?}"
                );
            }
        }
    }
}

#[test]
fn warm_glyph_word_wrapping_allocates_nothing() {
    let text = "❤️👨‍👩‍👧👍🏽e\u{301}".repeat(40);
    let mut rows = super::WrapArena::<true>::with_theme(crate::faces::current());
    let mut out = String::new();
    rows.wrap_into::<false>(&mut out, &text, 54, false, super::Hang::Marker, true);
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..20 {
            out.clear();
            rows.wrap_into::<false>(&mut out, &text, 54, false, super::Hang::Marker, true);
        }
    });
    assert_eq!(allocations, 0);
}

pub(super) const HEADER_GLYPHS: [&str; 3] = ["界", "e\u{301}", "👨‍👩‍👧"];

pub(super) fn assert_glyph_header<'a>(header: &'a str, glyph: &str, label: &str) -> &'a str {
    assert!(visible_width(header) <= 8, "{header:?}");
    let shown = header
        .trim_start_matches('╭')
        .trim_start_matches('─')
        .trim_start();
    let shown = shown.trim_end_matches('╮').trim_end_matches('─').trim_end();
    assert_eq!(shown.len() % glyph.len(), 0, "{header:?}");
    assert!(label.starts_with(shown), "{header:?}");
    shown
}

#[test]
fn oversized_timestamps_wrap_without_overflow_or_character_loss() {
    let date = "[2026-09-29 Tue 13:00 ++1w --2d]--[2026-09-30 Wed 14:00 +1m]";
    for width in [100, 54, 14] {
        let mut rows = super::WrapRows::with_theme(crate::faces::current());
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
        let mut rows = super::WrapArena::<true>::with_theme(crate::faces::current());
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
                rows.wrap_into::<false>(&mut out, &text, width, false, super::Hang::Marker, true);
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
        "\x1b[38;2;1;2;3mcode\x1b[0m words and a /long/path/that/breaks/at/the/edge ".repeat(40)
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
    let mut rows = super::WrapRows::with_theme(crate::faces::current());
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
    let mut rows = super::WrapRows::with_theme(crate::faces::current());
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
    assert!(
        colored
            .text
            .contains(&format!("{}↪", faces::LINE_WRAP_CONTINUATION.ansi))
    );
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
    let markdown = MARKDOWN_MODE.prepare("| Name | Value |\n| :--- | ---: |\n| a | 1 |\n", None);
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
    assert!(
        view.text
            .contains("\x1b[1;4;38;2;81;175;239mNumerical obstruction")
    );
    assert!(!view.text.contains("#part:numerical"));
}

#[test]
fn custom_id_labels_follow_validated_property_owners() {
    let source = "* Real\n:PROPERTIES:\n:CUSTOM_ID: shared\n:END:\n* Text impostor\n:CUSTOM_ID: shared\n* Fake\n#+begin_src org\n:CUSTOM_ID: shared\n#+end_src\nPlain :CUSTOM_ID: shared text.\nSee [[#shared]].\n";
    let view = render_view(source, 90, false, &Folds::new(), false);
    let shown = pere_text::strip_ansi(&view.text);
    assert!(shown.contains("See Real."), "{shown}");
    assert!(!shown.contains("See Fake."), "{shown}");
    let followed =
        crate::target_selection::internal_link(source, std::path::Path::new("test.org"), "#shared")
            .unwrap()
            .unwrap();
    assert!(matches!(
        followed,
        crate::target_selection::InternalLink::Here(crate::navigation_target::InitialTarget::Jump(
            crate::navigation_target::JumpTarget::Line(1)
        ))
    ));
}

#[test]
fn duplicate_custom_id_labels_match_ambiguous_link_resolution() {
    let source = "* First\n:PROPERTIES:\n:CUSTOM_ID: duplicate\n:END:\n* Second\n:PROPERTIES:\n:CUSTOM_ID: duplicate\n:END:\nSee [[#duplicate]].\n";
    let view = render_view(source, 90, false, &Folds::new(), false);
    let shown = pere_text::strip_ansi(&view.text);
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
        .map(pere_text::strip_ansi)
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
    let plain = pere_text::strip_ansi(output);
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
        theme: crate::faces::current(),
        source,
        width: 10,
        color: false,
        folded: &folds,
        show_drawers: false,
        highlight_source_blocks: false,
        layout: ParagraphLayout::for_tree(Decorations::Terminal),
        literals: LiteralView::NONE,
        todo: None,
        meta: None,
    };
    let mut output = RenderOutput::default();
    PositionRenderer::default().render(&request, &mut output);
    let visible = source.find('a').unwrap();
    let hidden = source.find("hidden").unwrap();
    assert!(output.provenance.iter().any(|run| run.kind.has_source()
        && run.source.start <= visible
        && visible < run.source.end));
    assert!(
        !output.provenance.iter().any(|run| run.kind.has_source()
            && run.source.start <= hidden
            && hidden < run.source.end)
    );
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
    assert!(
        view.text
            .contains(&format!("{}↪", faces::LINE_WRAP_CONTINUATION.ansi))
    );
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
            let input = document_input(source, &document, layout, 24, color, &folds);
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
                        assert!(
                            output.provenance.iter().any(|run| {
                                run.kind == Kind::Replacement && run.source == range
                            })
                        );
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
                theme: crate::faces::current(),
                source,
                width: 80,
                color: true,
                folded: &Folds::new(),
                show_drawers,
                highlight_source_blocks: false,
                layout: ParagraphLayout::for_mode(crate::mode::mode_for(path)),
                literals: document.literals().view(0..source.len()),
                todo: None,
                meta: None,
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
            theme: crate::faces::current(),
            source,
            width: 100,
            color: true,
            folded: &Folds::new(),
            show_drawers: false,
            highlight_source_blocks: false,
            layout: ParagraphLayout::for_mode(crate::mode::mode_for(path)),
            literals: document.literals().view(0..source.len()),
            todo: None,
            meta: None,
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
        assert!(
            output
                .positioned_boundary(&document, 0, &position)
                .is_some()
        );
        assert!(output.mapped_boundary(&document, 0, &position).is_some());
        assert_eq!(output.row_for_position(&document, 0, &position), Some(0));
        assert_eq!(
            output.row_for_position_legacy(&document, 0, &position),
            Some(0)
        );
        assert!(
            output
                .plain_boundary_for_position_kind_legacy(&document, 0, &position, false)
                .is_none()
        );
        assert_eq!(
            output.presented_boundary_for_position(&document, 0, &position),
            Some((0, end))
        );
    }
}
#[test]
fn nearest_visible_position_uses_replacement_endpoints_and_blank_proofs() {
    use super::{
        RenderOutput,
        provenance::{Kind, Run},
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
    assert!(
        output
            .nearest_visible_position(&document, 0, &point)
            .is_none()
    );
    assert!(
        output
            .nearest_visible_position(
                &document,
                1,
                &document.position(2, Affinity::Before).unwrap()
            )
            .is_none()
    );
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
        assert!(
            shown
                .text
                .lines()
                .any(|line| line.trim() == "#+startup: overview")
        );
        assert_eq!(shown.source_lines[0], Some(1));
        assert_eq!(shown.source_lines[1], Some(2));
        assert!(shown.headings.iter().any(|heading| heading.title == "meta"));
        let mut folded = Folds::new();
        folded.set(source.find("* meta").unwrap(), Some(Fold::Subtree));
        let folded = render_view(source, width, false, &folded, true);
        assert!(
            folded
                .headings
                .iter()
                .any(|heading| heading.title == "meta")
        );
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
                    1 => face.attrs |= pere_render::Face::BOLD,
                    2 => face.attrs |= pere_render::Face::DIM,
                    3 => face.attrs |= pere_render::Face::ITALIC,
                    4 => face.attrs |= pere_render::Face::UNDERLINE,
                    7 => face.attrs |= pere_render::Face::REVERSE,
                    9 => face.attrs |= pere_render::Face::STRIKE,
                    22 => face.attrs &= !(pere_render::Face::BOLD | pere_render::Face::DIM),
                    23 => face.attrs &= !pere_render::Face::ITALIC,
                    24 => face.attrs &= !pere_render::Face::UNDERLINE,
                    27 => face.attrs &= !pere_render::Face::REVERSE,
                    29 => face.attrs &= !pere_render::Face::STRIKE,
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
        let source = format!(
            "* Card\n{opener}\n:original-file:\n:EMPTY:   \n:TEXT: retained value\n:LINK: [[https://example.invalid/c317][Neighbor link]] tail\n:DATE: [2026-10-03 Sat] tail\n:END:\nBody marker \\alpha.\n"
        );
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
                        styled[leading..leading + key_end].iter().all(
                            |(_, face)| *face == Some(drawer_style(faces::ORG_SPECIAL_KEYWORD))
                        ),
                        "{opener} line {line}: {plain}"
                    );
                    if line == 4 || line == 5 {
                        assert!(styled[leading + key_end..].iter().all(
                            |(_, face)| *face == Some(drawer_style(faces::ORG_PROPERTY_VALUE))
                        ));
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
                        assert!(
                            styled[start..start + token.len()]
                                .iter()
                                .all(|(_, actual)| *actual == Some(drawer_style(face)))
                        );
                        let tail = plain.find(" tail").unwrap();
                        assert!(styled[tail..].iter().all(
                            |(_, face)| *face == Some(drawer_style(faces::ORG_PROPERTY_VALUE))
                        ));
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
                !hidden.text.contains("original-file") && !hidden.text.contains("Neighbor link")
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
    let source =
        "* Notes\nJump to <<anchor>>.\n#+begin_src sh\necho yes # (ref:sample_day)\n#+end_src\n";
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
    let plain = pere_text::strip_ansi(&colored);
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
        theme: crate::faces::current(),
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
        meta: None,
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
    pere_text::strip_ansi(&markdown_view(source, 70))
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
                let plain = pere_text::strip_ansi(&view.text);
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
                    assert!(
                        hits.iter()
                            .all(|hit| view.source_lines[hit.row] == Some(expected_line))
                    );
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

    crate::faces::show_emphasis_markers();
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
    crate::faces::activate(&[]);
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

const MARKER: crate::faces::FaceId = super::ORG_MARKER_COLOR;

#[test]
fn org_emphasis_markers_show_in_the_marker_face_when_the_theme_shows_them() {
    crate::faces::show_emphasis_markers();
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
    crate::faces::activate(&[]);
}

#[test]
fn org_emphasis_markers_are_hidden_by_default() {
    let source = "* Title *bold* rest\n=verb= ~code~ *bold* _under_ +strike+ *a _u_ b* `tick`.\n\n\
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
    let source = format!("#+begin_example\n,#+begin_src rust\n{line}\n,#+end_src\n#+end_example\n");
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
    if !cfg!(pere_embed_test_corpus) {
        for (path, bytes) in [
            crate::test_fixtures::checkout_fixture("README.md"),
            crate::test_fixtures::checkout_fixture("tests/corpus/agents-guide.md"),
            crate::test_fixtures::checkout_fixture("tests/corpus/performance.org"),
            crate::test_fixtures::checkout_fixture("notes/C1/report--code-review-2026-09-28.org"),
        ] {
            let text = std::str::from_utf8(&bytes).unwrap();
            let masked = super::mask_unclosed_markers(text);
            assert_eq!(
                parse_shape(text),
                parse_shape(masked.as_deref().unwrap_or(text)),
                "{path}"
            );
        }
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
    let markdown = pere_text::strip_ansi(&markdown_view("x_{1} y^{2}\n", 80));
    assert!(markdown.contains("x_{1} y^{2}"), "{markdown}");
}

#[test]
fn org_entities_render_as_glyphs() {
    let source =
        "* \\alpha heading\n\\alpha, \\beta{} and \\to x, \\nbsp{}y, \\notanentity.\n\n| \\pi |\n";
    let (_, rows) = org_rows(source, 80);
    assert!(rows[0].contains("α heading"), "{rows:?}");
    assert!(
        rows[1].contains("α, β and → x, \u{a0}y, \\notanentity."),
        "{rows:?}"
    );
    assert!(rows.iter().any(|row| row.contains("│ π │")), "{rows:?}");
    let markdown = pere_text::strip_ansi(&markdown_view("A \\alpha here.\n", 80));
    assert!(markdown.contains("\\alpha"), "{markdown}");
}

const LONG_HEADING: &str =
    "* TODO [#A] Alpha bravo charlie delta echo foxtrot golf hotel :one:two:\nbody\n** Next\n";

fn plain_rows(source: &str, width: usize) -> (super::RenderOutput, Vec<String>) {
    let view = render_view(source, width, true, &Folds::new(), false);
    let rows = view.text.lines().map(pere_text::strip_ansi).collect();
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
    assert!(
        view.source_lines[1..rows.len()]
            .iter()
            .all(|line| *line == Some(2))
    );
    assert!(
        view.source_first_lines[1..rows.len()]
            .iter()
            .all(|line| *line == Some(2))
    );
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
    assert!(
        view.source_lines[1..rows.len()]
            .iter()
            .all(|line| *line == Some(2))
    );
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
    assert!(
        view.source_lines
            .iter()
            .take(rows.len())
            .all(|line| *line == Some(1))
    );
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

#[test]
fn wrapping_budget_keeps_the_full_prefix_for_words_and_styles() {
    for text in [
        "alpha βeta ".repeat(100),
        "https://example.invalid/".to_owned() + &"長".repeat(200),
        format!("\x1b[31m{}\x1b[0m", "styled ".repeat(100)),
    ] {
        for width in [100, 54] {
            let mut full = super::WrapArena::<false>::with_theme(crate::faces::current());
            full.wrap(&text, width, false, super::Hang::Marker, true);
            for limit in [1, 2, 4] {
                let mut bounded = super::WrapArena::<false> {
                    theme: Some(crate::faces::current()),
                    row_limit: Some(limit),
                    ..Default::default()
                };
                bounded.wrap(&text, width, false, super::Hang::Marker, true);
                let actual: Vec<_> = bounded.rows().map(pere_text::strip_ansi).collect();
                let expected: Vec<_> = full.rows().take(limit).map(pere_text::strip_ansi).collect();
                assert_eq!(actual, expected);
                assert_eq!(bounded.ranges.len(), limit);
            }
        }
    }
}

pub(in crate::render) mod inline_classification;

#[test]
fn ascii_prefix_remainder_handles_case_and_boundaries() {
    use super::strip_prefix_ascii_ci;
    assert_eq!(
        strip_prefix_ascii_ci("#+BeGiN_src λ", "#+begin_"),
        Some("src λ")
    );
    assert_eq!(strip_prefix_ascii_ci("#+beg", "#+begin_"), None);
    assert_eq!(strip_prefix_ascii_ci("λtext", "x"), None);
    assert_eq!(strip_prefix_ascii_ci("ABC", "abc"), Some(""));
}

#[test]
fn outline_rows_keep_link_cells_and_original_targets() {
    use super::{Decorations, KeywordMarkers, OutlineRow, TodoKeywords, outline_rows};
    let source = "* Plain\n* Linked CUT [[file:target.org][Link]]\n";
    let second = source.find("* Linked").unwrap();
    let cut = source.find("CUT ").unwrap() - second;
    let rows = outline_rows(
        source,
        crate::document::LiteralView::NONE,
        &TodoKeywords::scan(source),
        [0, second].into_iter().map(|offset| OutlineRow {
            offset,
            level: 1,
            id: None,
            title_cut: (offset == second).then_some((cut, cut + 4)),
        }),
        80,
        false,
        Decorations::Terminal,
        KeywordMarkers::Off,
        None,
    );
    assert_eq!(rows.links.len(), 1);
    let (row, link) = &rows.links[0];
    assert_eq!(*row, 1);
    assert_eq!(link.target, "file:target.org");
    assert_eq!(
        &source[link.offset..link.offset + link.target.len()],
        link.target
    );
    let plain = pere_text::strip_ansi(&rows.lines[1]);
    assert!(plain.contains("Link"));
    assert!(link.end > link.start);
}

/// A table under the key-column attribute keeps a readable description at
/// phone width in the fused pass, coloured and plain, and in the reference
/// renderer.
#[test]
fn key_column_tables_keep_a_readable_description_at_phone_width() {
    let long = "a description long enough to wrap over several rows of a narrow table";
    let source = format!(
        "* Keys\n\n{}\n| Keys | Command |\n|-\n\
         | <modeline-filename> <down-mouse-1>, <modeline-filename> <mouse-1> \
         | core/mouse-drag-vertical-line — {long} |\n",
        super::KEY_COLUMN_ATTRIBUTE
    );
    let description_cells = |text: &str| {
        let row = text
            .lines()
            .find(|line| line.contains("Command"))
            .unwrap_or_else(|| panic!("{text}"));
        let parts: Vec<_> = row.split('│').collect();
        assert_eq!(parts.len(), 4, "{text}");
        unicode_width::UnicodeWidthStr::width(parts[2])
    };
    for text in [
        pere_text::strip_ansi(&render(&source, 54, true)),
        render(&source, 54, false),
        reference_text(&source, 54),
    ] {
        assert!(description_cells(&text) >= 30, "{text}");
        assert!(!text.contains("attr_pere"), "{text}");
    }
    // Without the attribute the same table keeps the generic fit.
    let plain_table = source.replace(super::KEY_COLUMN_ATTRIBUTE, "");
    assert!(description_cells(&render(&plain_table, 54, false)) < 30);
}
