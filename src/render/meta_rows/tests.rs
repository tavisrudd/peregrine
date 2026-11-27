use super::super::{
    Decorations, Drawn, ParagraphLayout, RenderInput, RenderOutput, RendererImpl, provenance::Kind,
    render_reference_with_policy,
};
use super::MetaRows;
use crate::document::generated::Region;
use crate::document::literals::LiteralView;
use crate::folds::Folds;
use crate::glyph_width::visible_width;
use crate::position::Affinity;
use crate::provenance::Role;

/// A card whose title the first heading already holds: card rows only.
const CARD: &str = "* COMMENT meta\n:PROPERTIES:\n:CARD_ID: C1\n:GROUPS: C2, C3\n:DEPENDS_ON: C4 C5\n:END:\n#+title: Body\n\n* Body\ntext\n";

/// The document of `source` as a card file, kept for the test's life so
/// its rows can borrow it.
fn card_document(source: &str) -> &'static crate::document::OutlineDocument {
    let path = std::path::Path::new("notes/C1/index.org");
    Box::leak(Box::new(crate::document::OutlineDocument::from_source(
        crate::mode::mode_for(path),
        source,
        path,
    )))
}

fn card_rows(source: &str) -> Option<MetaRows<'static>> {
    MetaRows::of(card_document(source))
}

fn input<'a>(
    source: &'a str,
    folds: &'a Folds,
    width: usize,
    color: bool,
    decorations: Decorations,
) -> RenderInput<'a> {
    RenderInput {
        theme: crate::faces::current(),
        source,
        width,
        color,
        folded: folds,
        show_drawers: false,
        highlight_source_blocks: false,
        layout: ParagraphLayout::for_tree(decorations),
        literals: LiteralView::NONE,
        todo: None,
        meta: card_rows(source),
    }
}

/// The fused render of `input`, checked against the reference renderer.
fn render(input: &RenderInput<'_>) -> RenderOutput {
    let mut fused = RenderOutput::default();
    RendererImpl::<true>::default().render(input, &mut fused);
    assert!(fused.fallback.is_none(), "{:?}", fused.fallback);
    let reference = render_reference_with_policy::<true, false>(input, None);
    assert_eq!(fused.text, reference.text);
    assert_eq!(fused.source_lines, reference.source_lines);
    assert_eq!(fused.source_first_lines, reference.source_first_lines);
    assert_eq!(fused.drawn, reference.drawn);
    assert_eq!(fused.meta_rows, reference.meta_rows);
    let sourced = |output: &RenderOutput| {
        output
            .provenance
            .iter()
            .filter(|run| run.kind.has_source())
            .cloned()
            .collect::<Vec<_>>()
    };
    assert_eq!(sourced(&fused), sourced(&reference));
    fused
}

/// `output` with each source range on the metadata rows, which name the
/// buffer's generated copy of the lines after `source`, moved onto the raw
/// bytes of `source` that the copy repeats, so assertions name file bytes.
fn on_raw(source: &str, mut output: RenderOutput) -> RenderOutput {
    let document = card_document(source);
    output.bind_positions(document, document.body_range().start);
    output.map_revision = None;
    let raw = |range: std::ops::Range<usize>| {
        let start = document
            .body_offset(document.body_byte(range.start))
            .unwrap_or(range.start);
        start..start + range.len()
    };
    for run in &mut output.provenance {
        run.source = raw(run.source.clone());
    }
    for drawn in &mut output.drawn {
        let target = raw(drawn.target.0..drawn.target.1);
        drawn.target = (target.start, target.end);
    }
    output
}

fn rows(output: &mut RenderOutput) -> Vec<String> {
    output.index_rows();
    output.plain_rows().map(str::to_owned).collect()
}

/// The source bytes a glyph at `rendered` stands for, and its run kind.
fn origin(output: &RenderOutput, rendered: usize) -> (Kind, std::ops::Range<usize>) {
    let run = output
        .provenance
        .iter()
        .find(|run| {
            matches!(run.kind, Kind::Copied | Kind::Replacement) && run.rendered.contains(&rendered)
        })
        .unwrap_or_else(|| panic!("no run at {rendered}"));
    let at = rendered - run.rendered.start;
    match run.kind {
        Kind::Copied => (
            Kind::Copied,
            run.source.start + at..run.source.start + at + 1,
        ),
        kind => (kind, run.source.clone()),
    }
}

#[test]
fn card_rows_render_from_the_drawer_in_both_renderers() {
    let folds = Folds::new();
    for color in [false, true] {
        for width in [100, 54] {
            let mut output = render(&input(CARD, &folds, width, color, Decorations::Terminal));
            let rows = rows(&mut output);
            assert_eq!(rows[..2], ["Groups: C2, C3", "Depends on: C4, C5"]);
            assert_eq!(output.source_lines[..2], [None, None]);
            assert!(rows[2].contains("Body"));
            // The heading below keeps its row.
            assert_eq!(output.headings[0].row, 2);
        }
    }
    // A card without either property, and plain text, have no card rows.
    let bare = "* COMMENT meta\n:PROPERTIES:\n:CARD_ID: C1\n:END:\n* Body\n";
    assert_eq!(card_rows(bare), None);
    assert_eq!(
        card_rows("* Body\n:PROPERTIES:\n:GROUPS: C1\n:END:\n"),
        None
    );
}

#[test]
fn every_card_row_glyph_names_its_drawer_byte() {
    let folds = Folds::new();
    let output = on_raw(
        CARD,
        render(&input(CARD, &folds, 100, false, Decorations::Terminal)),
    );
    let groups = CARD.find("GROUPS").unwrap();
    let depends = CARD.find("DEPENDS_ON").unwrap();
    let row = &output.text[..output.text.find('\n').unwrap()];
    assert_eq!(row, "Groups: C2, C3");
    // `G` is the key's own letter; the lowered letters stand for theirs.
    assert_eq!(origin(&output, 0), (Kind::Copied, groups..groups + 1));
    for letter in 1..6 {
        assert_eq!(
            origin(&output, letter),
            (Kind::Replacement, groups + letter..groups + letter + 1)
        );
    }
    assert_eq!(origin(&output, 6), (Kind::Copied, groups + 6..groups + 7));
    let ids = CARD.find("C2, C3").unwrap();
    for (offset, _) in "C2, C3".char_indices() {
        assert_eq!(
            origin(&output, 8 + offset),
            (Kind::Copied, ids + offset..ids + offset + 1)
        );
    }
    // The leading colon is hidden syntax at the label's start.
    assert!(output.provenance.iter().any(|run| run.kind == Kind::Hidden
        && run.rendered == (0..0)
        && run.source == (groups - 1..groups)));
    let second = row.len() + 1;
    assert_eq!(
        &output.text[second..second + "Depends on: C4, C5".len()],
        "Depends on: C4, C5"
    );
    // `_` shows as a space; the spaces between two IDs show as `, `.
    assert_eq!(
        origin(&output, second + 7),
        (Kind::Replacement, depends + 7..depends + 8)
    );
    let gap = CARD.find("C4 C5").unwrap() + 2;
    for comma in [second + 14, second + 15] {
        assert_eq!(origin(&output, comma), (Kind::Replacement, gap..gap + 1));
    }
}

#[test]
fn card_ids_are_links_to_their_own_bytes() {
    let folds = Folds::new();
    let output = on_raw(
        CARD,
        render(&input(CARD, &folds, 100, true, Decorations::Terminal)),
    );
    let groups = CARD.find(":GROUPS: ").unwrap() + ":GROUPS: ".len();
    let depends = CARD.find(":DEPENDS_ON: ").unwrap() + ":DEPENDS_ON: ".len();
    let expected = [
        Drawn::card(groups, groups + 2),
        Drawn::card(groups + 4, groups + 6),
        Drawn::card(depends, depends + 2),
        Drawn::card(depends + 3, depends + 5),
    ];
    assert_eq!(output.drawn[..4], expected);
    assert_eq!(output.drawn[1].target_text(CARD), "file:../C3/index.org");
    let mut output = output;
    output.index_rows();
    let links: Vec<_> = (0..2)
        .flat_map(|row| output.links_on(row).iter().map(|link| link.drawn))
        .collect();
    assert_eq!(links, expected);
    // Links count on rows without a source line only within the metadata
    // rows the writer recorded.
    assert_eq!(output.meta_rows, 2);
    output.meta_rows = 0;
    output.index_rows();
    assert!((0..2).all(|row| output.links_on(row).is_empty()));
}

#[test]
fn wide_card_rows_wrap_without_cutting_ids() {
    let folds = Folds::new();
    let source = CARD.replace("C2, C3", "C779, C780, C781, C782");
    for color in [false, true] {
        let mut output = render(&input(&source, &folds, 12, color, Decorations::Terminal));
        assert_eq!(
            rows(&mut output)[..5],
            [
                "Groups:",
                "C779, C780,",
                "C781, C782",
                "Depends on:",
                "C4, C5"
            ]
        );
        let mut output = render(&input(&source, &folds, 28, color, Decorations::Terminal));
        assert_eq!(
            rows(&mut output)[..3],
            [
                "Groups: C779, C780, C781,",
                "        C782",
                "Depends on: C4, C5"
            ]
        );
        if color {
            // The wrapped row's ID is still a link, the fourth drawn.
            assert_eq!(output.links_on(1).len(), 1);
            assert_eq!(output.links_on(1)[0].drawn, output.drawn[3]);
        }
    }
    // Plain rows never wrap.
    let mut output = render(&input(&source, &folds, 12, false, Decorations::Plain));
    assert_eq!(rows(&mut output)[0], "Groups: C779, C780, C781, C782");
}

#[test]
fn values_that_are_not_card_ids_show_as_typed() {
    let folds = Folds::new();
    let source = CARD.replace(":GROUPS: C2, C3", ":GROUPS:  C999,,not-an-id C1/../x");
    let mut output = on_raw(
        &source,
        render(&input(&source, &folds, 100, true, Decorations::Terminal)),
    );
    assert_eq!(rows(&mut output)[0], "Groups: C999,,not-an-id C1/../x");
    let links = output.links_on(0);
    assert_eq!(links.len(), 1, "only the card ID is a link");
    let at = source.find("C999").unwrap();
    assert_eq!(links[0].drawn, Drawn::card(at, at + 4));
}

#[test]
fn card_rows_respect_the_row_limit() {
    let folds = Folds::new();
    let input = input(CARD, &folds, 100, false, Decorations::Terminal);
    let mut fused = RenderOutput::default();
    RendererImpl::<true>::default().render_with_budget(&input, &mut fused, Some(1));
    assert_eq!(fused.text, "Groups: C2, C3\n");
}

/// With drawers shown, the drawer's lines paint twice: as the card rows,
/// from the buffer's generated copy, and as the raw drawer, where IDs show
/// as typed. The two are distinct text: a raw byte resolves to the raw row
/// and its copy to the card row, before and after a character.
#[test]
fn shown_drawer_bytes_and_their_copies_resolve_to_their_own_rows() {
    let document = card_document(CARD);
    let folds = Folds::new();
    let input = RenderInput {
        show_drawers: true,
        ..input(CARD, &folds, 100, true, Decorations::Terminal)
    };
    let mut output = render(&input);
    let base = document.body_range().start;
    output.bind_positions(document, base);
    output.index_rows();
    let rows: Vec<_> = output.plain_rows().map(str::to_owned).collect();
    let row_of = |needle: &str| {
        rows.iter()
            .position(|row| row.contains(needle))
            .unwrap_or_else(|| panic!("{rows:?}"))
    };
    let groups = row_of(":GROUPS:");
    let depends = row_of(":DEPENDS_ON:");
    assert!(groups > 1, "{rows:?}");
    assert!(output.links_on(groups).is_empty(), "raw IDs are not links");
    let text = document.prepared_text();
    for (id, raw_row, card_row) in [
        ("C2", groups, 0),
        ("C3", groups, 0),
        ("C4", depends, 1),
        ("C5", depends, 1),
    ] {
        let region = Region::new(document.generated().unwrap());
        let span = if card_row == 0 {
            region.groups().unwrap()
        } else {
            region.depends_on().unwrap()
        };
        let copy = span.value.0 + text[span.value.0..span.value.1].find(id).unwrap();
        let raw = document.body_range().start + CARD.find(id).unwrap();
        for (at, row) in [(raw, raw_row), (copy, card_row)] {
            for (byte, affinity) in [
                (at, Affinity::Before),
                (at + 1, Affinity::Before),
                (at + 2, Affinity::After),
            ] {
                let position = document.position(byte, affinity).unwrap();
                assert_eq!(
                    output.row_for_position(document, base, &position),
                    Some(row),
                    "{id} {byte} {affinity:?}"
                );
            }
        }
    }
}

/// A row limit never makes a row run past the width: writing stops at the
/// break that would pass it.
#[test]
fn a_row_limit_stops_writing_instead_of_overrunning_the_width() {
    let folds = Folds::new();
    let source = CARD.replace("C2, C3", "C779, C780, C781, C782");
    let input = input(&source, &folds, 12, false, Decorations::Terminal);
    for limit in 1..6 {
        let mut fused = RenderOutput::default();
        RendererImpl::<true>::default().render_with_budget(&input, &mut fused, Some(limit));
        let rows: Vec<_> = fused.text.lines().collect();
        assert!(rows.len() <= limit, "{limit}: {rows:?}");
        for row in &rows {
            assert!(visible_width(row) <= 12, "{limit}: {row:?}");
        }
    }
    let mut fused = RenderOutput::default();
    RendererImpl::<true>::default().render_with_budget(&input, &mut fused, Some(2));
    assert_eq!(fused.text, "Groups:\nC779, C780,\n");
}

/// A card with a title row: its state, markup and a link.
const TITLED: &str = "* COMMENT meta\n:PROPERTIES:\n:CARD_ID: C1\n:TODO_STATE: DONE\n:GROUPS: C2\n:END:\n#+title:  Read *bold* [[https://example.com][the example]] now\n\n* Body\ntext\n";

#[test]
fn the_title_row_renders_from_the_title_line_and_state() {
    let folds = Folds::new();
    let mut output = on_raw(
        TITLED,
        render(&input(TITLED, &folds, 100, true, Decorations::Terminal)),
    );
    let rows = rows(&mut output);
    assert_eq!(
        rows[..2],
        ["Title: DONE Read bold the example now", "Groups: C2"]
    );
    assert_eq!(output.source_lines[..2], [None, None]);
    let key = TITLED.find("title:").unwrap();
    let plain = output.plain_rows().next().unwrap().to_owned();
    let text = &output.text[..output.text.find('\n').unwrap()];
    let at = |needle: &str| {
        let shown = plain.find(needle).unwrap();
        // The coloured row's glyph offset: the n-th plain byte.
        let mut seen = 0;
        let mut index = 0;
        let bytes = text.as_bytes();
        while index < bytes.len() {
            if bytes[index] == 0x1b {
                index = pere_text::escape_end(bytes, index);
                continue;
            }
            if seen == shown {
                return index;
            }
            seen += 1;
            index += 1;
        }
        panic!("{needle}")
    };
    // `T` stands for `t`; the rest of the label is the key's own bytes.
    assert_eq!(
        origin(&output, at("Title")),
        (Kind::Replacement, key..key + 1)
    );
    assert_eq!(
        origin(&output, at("itle")),
        (Kind::Copied, key + 1..key + 2)
    );
    let state = TITLED.find("DONE").unwrap();
    assert_eq!(
        origin(&output, at("DONE")),
        (Kind::Copied, state..state + 1)
    );
    let bold = TITLED.find("bold").unwrap();
    assert_eq!(origin(&output, at("bold")), (Kind::Copied, bold..bold + 1));
    let example = TITLED.find("the example").unwrap();
    assert_eq!(
        origin(&output, at("the example")),
        (Kind::Copied, example..example + 1)
    );
    // `#+` and the emphasis markers are hidden syntax.
    for hidden in [key - 2..key, bold - 1..bold, bold + 4..bold + 5] {
        assert!(
            output
                .provenance
                .iter()
                .any(|run| run.kind == Kind::Hidden && run.source == hidden),
            "{hidden:?}"
        );
    }
    // The title's link is an ordinary drawn link over its own target bytes.
    let target = TITLED.find("https://example.com").unwrap();
    let link = Drawn::link(target, target + "https://example.com".len());
    assert_eq!(output.drawn[0], link);
    let hits = output.links_on(0);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].drawn, link);
    assert_eq!(&plain[hits[0].plain.0..hits[0].plain.1], "the example");
}

/// The title's markup renders as the same text renders in the body, in
/// every output style: the viewer's, `--pretty`, plain and `--plain`.
#[test]
fn title_markup_renders_as_body_text_does() {
    let folds = Folds::new();
    for title in [
        // C1066 and C1170, titles naming generated buffers.
        "C1066 — Link followed from *log* dropped when the log refreshes",
        "C1170 — *help* key column at phone width",
        "Read *bold* [[https://example.com][the example]] and =code=",
    ] {
        let source = format!("#+title: {title}\n\n* Heading\n{title}\n");
        for (color, decorations) in [
            (true, Decorations::Terminal),
            (false, Decorations::Terminal),
            (false, Decorations::Plain),
        ] {
            let path = std::path::Path::new("x.org");
            let document = crate::document::OutlineDocument::from_source(
                crate::mode::mode_for(path),
                &source,
                path,
            );
            let input = RenderInput {
                meta: MetaRows::of(&document),
                ..input(&source, &folds, 200, color, decorations)
            };
            let mut output = render(&input);
            let rows = rows(&mut output);
            let body = rows.last().unwrap().trim();
            assert_eq!(
                rows[0].strip_prefix("Title: "),
                Some(body),
                "{title} {color} {decorations:?}: {rows:?}"
            );
        }
    }
}

#[test]
fn a_long_title_wraps_under_its_value() {
    let folds = Folds::new();
    let source = TITLED.replace("now", "and then some more words after it");
    for width in [30, 54] {
        let mut output = render(&input(&source, &folds, width, true, Decorations::Terminal));
        let rows = rows(&mut output);
        let title: Vec<_> = rows
            .iter()
            .take_while(|row| !row.starts_with("Groups"))
            .collect();
        assert!(title.len() > 1, "{width}: {rows:?}");
        for row in &title {
            assert!(visible_width(row) <= width, "{width}: {row}");
            assert!(!row.contains('…'));
        }
        assert!(
            title[1].starts_with("       "),
            "{width}: hung under the value"
        );
        let words: Vec<_> = title
            .iter()
            .flat_map(|row| row.split_whitespace())
            .collect();
        assert_eq!(
            words.join(" "),
            "Title: DONE Read bold the example and then some more words after it"
        );
    }
}

#[test]
fn the_title_row_shows_only_a_distinct_title() {
    let rows = |source: &str| {
        let path = std::path::Path::new("x.org");
        let document = crate::document::OutlineDocument::from_source(
            crate::mode::mode_for(path),
            source,
            path,
        );
        MetaRows::of(&document).is_some_and(|rows| rows.region.title().is_some())
    };
    assert!(!rows("#+title: Alpha\n* Alpha\n"));
    assert!(!rows("#+TITLE: alpha plan\n* ALPHA PLAN\n"));
    assert!(!rows("#+TITLE: Plan\n* TODO The plan for today\n"));
    assert!(!rows("#+TITLE: [[https://example.com][Alpha]]\n* Alpha\n"));
    assert!(!rows("#+TITLE: [[]]\n* Root\n"));
    assert!(!rows("Body.\n* Alpha\n"));
    assert!(rows("#+TITLE: Plan for today\n* Plan\n"));
    assert!(rows("#+TITLE: Notes\nBody.\n"));
    // The meta heading is not the first heading.
    assert!(rows(
        "* COMMENT meta\n:PROPERTIES:\n:CARD_ID: C1\n:END:\n#+title: meta\n* Body\n"
    ));
    // A value right after the colon still renders.
    assert!(rows("#+title:Tight\n* Body\n"));
}

/// Every glyph of the title rows names the bytes it shows: a copied glyph is
/// its own source text, a replacement stands for bytes of the title line, and
/// nothing readable is left without a run. In colour and plain, wrapped and
/// not.
#[test]
fn every_title_glyph_names_its_own_bytes() {
    let folds = Folds::new();
    for title in [
        "Read *bold* now",
        "*see [[https://a.org][a link]] here* end",
        "[[https://b.org][a *bold* label]] end",
        "漢字のタイトル *強調* です",
        "Ship it 🚀 *now* 🎉 done",
        "Tab\there *x* y",
        "[[https://c.org][漢字漢字漢字漢字漢字漢字漢字漢字漢字漢字]] tail",
    ] {
        let source = format!("#+title: {title}\n\n* Heading\ntext\n");
        let line = 0..source.find('\n').unwrap();
        let key = source.find("title").unwrap();
        let path = std::path::Path::new("x.org");
        let document = crate::document::OutlineDocument::from_source(
            crate::mode::mode_for(path),
            &source,
            path,
        );
        for (color, decorations) in [
            (true, Decorations::Terminal),
            (false, Decorations::Terminal),
            (false, Decorations::Plain),
        ] {
            for width in [12, 30, 200] {
                let case = format!("{title:?} {color} {decorations:?} {width}");
                let input = RenderInput {
                    meta: MetaRows::of(&document),
                    ..input(&source, &folds, width, color, decorations)
                };
                let output = on_raw(&source, render(&input));
                let title_rows = output
                    .source_lines
                    .iter()
                    .take_while(|line| line.is_none())
                    .count();
                assert!(title_rows > 0, "{case}");
                let end = output
                    .text
                    .match_indices('\n')
                    .nth(title_rows - 1)
                    .unwrap()
                    .0;
                let bytes = output.text.as_bytes();
                let mut at = 0;
                let mut shown = String::new();
                while at < end {
                    if bytes[at] == 0x1b {
                        at = pere_text::escape_end(bytes, at);
                        continue;
                    }
                    let ch = output.text[at..].chars().next().unwrap();
                    let run = output.provenance.iter().find(|run| {
                        run.rendered.contains(&at)
                            && matches!(
                                run.kind,
                                Kind::Copied | Kind::Replacement | Kind::Decoration(Role::None)
                            )
                    });
                    match run {
                        Some(run) if run.kind == Kind::Copied => {
                            let from = run.source.start + at - run.rendered.start;
                            assert_eq!(
                                &source[from..from + ch.len_utf8()],
                                ch.to_string(),
                                "{case} at {at}"
                            );
                        }
                        Some(run) if run.kind == Kind::Replacement => {
                            assert!(
                                line.start <= run.source.start && run.source.end <= line.end,
                                "{case}: {ch:?} stands for {:?}",
                                &source[run.source.clone()]
                            );
                            if ch == 'T' && shown.is_empty() {
                                assert_eq!(run.source, key..key + 1, "{case}");
                            }
                            if ch == ' ' && source[run.source.clone()] == *"\t" {
                                assert!(title.contains('\t'));
                            }
                        }
                        Some(_) => assert!(ch.is_whitespace(), "{case}: {ch:?} is decoration"),
                        None => assert!(ch.is_whitespace(), "{case}: {ch:?} has no run"),
                    }
                    if ch != '\n' {
                        shown.push(ch);
                    }
                    at += ch.len_utf8();
                }
                assert!(shown.starts_with("Title:"), "{case}: {shown:?}");
                // The tab shows as a space standing for its byte, or is
                // hidden syntax where the row breaks at it.
                if title.contains('\t') {
                    let tab = source.find('\t').unwrap();
                    assert!(
                        output.provenance.iter().any(|run| {
                            matches!(run.kind, Kind::Replacement | Kind::Hidden)
                                && run.source == (tab..tab + 1)
                        }),
                        "{case}"
                    );
                }
            }
        }
    }
}
