use super::super::{
    provenance::Kind, render_reference_with_policy, Decorations, Drawn, ParagraphLayout,
    RenderInput, RenderOutput, RendererImpl,
};
use super::CardRows;
use crate::folds::Folds;

const CARD: &str = "* COMMENT meta\n:PROPERTIES:\n:CARD_ID: C1\n:GROUPS: C2, C3\n:DEPENDS_ON: C4 C5\n:END:\n#+title: Card\n\n* Body\ntext\n";

fn card_rows(source: &str) -> Option<CardRows> {
    let path = std::path::Path::new("notes/C1/index.org");
    let document =
        crate::document::OutlineDocument::from_source(crate::mode::mode_for(path), source, path);
    let card = document.card_metadata()?;
    CardRows::of(&card, source.len())
}

fn input<'a>(
    source: &'a str,
    folds: &'a Folds,
    width: usize,
    color: bool,
    decorations: Decorations,
) -> RenderInput<'a> {
    RenderInput {
        theme: crate::tui::faces::current(),
        source,
        width,
        color,
        folded: folds,
        show_drawers: false,
        highlight_source_blocks: false,
        layout: ParagraphLayout::for_tree(decorations),
        literals: crate::document::LiteralView::NONE,
        todo: None,
        card: card_rows(source),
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
    let output = render(&input(CARD, &folds, 100, false, Decorations::Terminal));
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
    let output = render(&input(CARD, &folds, 100, true, Decorations::Terminal));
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
    let mut output = render(&input(&source, &folds, 100, true, Decorations::Terminal));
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

/// With drawers shown, the drawer's bytes paint twice: in the card rows and
/// in the raw drawer, where IDs show as typed. A byte alone resolves to the
/// card row's copy.
#[test]
fn shown_drawer_bytes_resolve_to_the_card_row_copy() {
    let path = std::path::Path::new("notes/C1/index.org");
    let document =
        crate::document::OutlineDocument::from_source(crate::mode::mode_for(path), CARD, path);
    let folds = Folds::new();
    let input = RenderInput {
        show_drawers: true,
        ..input(CARD, &folds, 100, true, Decorations::Terminal)
    };
    let mut output = render(&input);
    output.bind_positions(&document, 0);
    output.index_rows();
    let rows: Vec<_> = output.plain_rows().map(str::to_owned).collect();
    let raw = rows
        .iter()
        .position(|row| row.contains(":GROUPS:"))
        .unwrap_or_else(|| panic!("{rows:?}"));
    assert!(raw > 1, "{rows:?}");
    assert!(output.links_on(raw).is_empty(), "raw IDs are not links");
    for id in ["C2", "C3", "C4", "C5"] {
        let at = CARD.find(':').unwrap() + CARD[CARD.find(':').unwrap()..].find(id).unwrap();
        for affinity in [
            crate::document::Affinity::Before,
            crate::document::Affinity::After,
        ] {
            let position = document.position(at + 1, affinity).unwrap();
            let row = output.row_for_position(&document, 0, &position);
            assert!(matches!(row, Some(0 | 1)), "{id} {affinity:?}: {row:?}");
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
            assert!(super::super::visible_width(row) <= 12, "{limit}: {row:?}");
        }
    }
    let mut fused = RenderOutput::default();
    RendererImpl::<true>::default().render_with_budget(&input, &mut fused, Some(2));
    assert_eq!(fused.text, "Groups:\nC779, C780,\n");
}
