use super::Fused;
use crate::document::LiteralView;
use crate::folds::{Fold, Folds};
use crate::render::{
    Decorations, ParagraphLayout, RenderInput, RenderOutput, Renderer, render_reference,
};
use crate::test_fixtures::fixture;
use std::fmt::Write;
use std::path::Path;

fn layout() -> ParagraphLayout {
    ParagraphLayout::for_mode(crate::mode::mode_for(Path::new("x.org")))
}

/// The viewer's render of `source`: drawers hidden, source blocks left
/// to the background highlighter.
fn input<'a>(source: &'a str, width: usize, color: bool, folded: &'a Folds) -> RenderInput<'a> {
    RenderInput {
        theme: crate::tui::faces::current(),
        source,
        width,
        color,
        folded,
        show_drawers: false,
        highlight_source_blocks: false,
        layout: layout(),
        literals: LiteralView::NONE,
        todo: None,
        meta: None,
    }
}

#[test]
fn a_section_reads_its_documents_keywords_in_both_renderers_without_allocating() {
    use crate::render::TodoKeywords;
    let whole = "#+TODO: NEXT(n) | FIXED\n#+TYP_TODO: BUG CLOSED\n* Intro\n";
    let section = "* FIXED Crash\n** NEXT child *bold*\n*** CLOSED gone\n** BUG typed\n";
    let todo = TodoKeywords::scan(&format!("{whole}{section}")).into_owned();
    let folds = Folds::new();
    for width in [100, 54] {
        for color in [false, true] {
            let with_document = RenderInput {
                theme: crate::tui::faces::current(),
                todo: Some(&todo),
                ..input(section, width, color, &folds)
            };
            let expected = render_reference(&with_document);
            let titles: Vec<_> = expected.headings.iter().map(|h| h.title.as_str()).collect();
            assert_eq!(titles, ["Crash", "child *bold*", "gone", "typed"]);
            let mut fused = Fused::default();
            fused.render(&with_document).expect("covered");
            assert_eq!(fused.text, expected.text, "width {width} color {color}");
            // Without the document the section's own text declares none.
            let alone = render_reference(&input(section, width, color, &folds));
            assert_eq!(alone.headings[0].title, "FIXED Crash");
            let mut fused = Fused::default();
            fused
                .render(&input(section, width, color, &folds))
                .expect("covered");
            assert_eq!(fused.text, alone.text);
        }
    }
    let mut renderer = crate::render::Renderer::default();
    let mut out = RenderOutput::default();
    let with_document = RenderInput {
        theme: crate::tui::faces::current(),
        todo: Some(&todo),
        ..input(section, 80, true, &folds)
    };
    for _ in 0..4 {
        renderer.render(&with_document, &mut out);
    }
    let ((), allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..3 {
            renderer.render(&with_document, &mut out);
        }
    });
    assert!(out.fallback.is_none());
    assert_eq!(allocations, 0);
}

#[test]
fn all_blank_and_separator_rows_have_explicit_recipes() {
    use super::super::{
        conversion::Facts,
        provenance::{self, Kind, Run},
    };
    let fixtures = [
        "",
        "\n \t\n",
        "#+title: Hidden\n#+options: toc:nil\n",
        "* H\nBody\n \t\nNext\n",
        "#+begin_center\n\n \t\n\n#+end_center\n",
        "#+begin_example\n\n \t\n\n#+end_example\n",
        "* H\nBody\n[[file:x][ ]]\nNext\n",
        "* H\n| a | b |\n|---+---|\n#+name: second\n| c | d |\n|---+---|\n",
        "* H\n:PROPERTIES:\n:ID: value\n\n:END:\nBody\n",
    ];
    for source in fixtures {
        for width in [100, 54, 18] {
            for color in [false, true] {
                for plain in [false, true] {
                    for drawers in [false, true] {
                        let folds = Folds::new();
                        let mut request = input(source, width, color, &folds);
                        request.show_drawers = drawers;
                        if plain {
                            request.layout.decorations = Decorations::Plain;
                        }
                        let mut actual = super::FusedImpl::<true, true> {
                            conversions: Some((std::sync::Arc::new(Facts::default()), 41)),
                            ..Default::default()
                        };
                        let mut oracle = super::FusedImpl::<true, true>::default();
                        actual.render(&request).unwrap();
                        oracle.render(&request).unwrap();
                        assert!(actual.paragraph.layout.has_disjoint_rows());
                        assert_eq!(actual.text, oracle.text);
                        assert_eq!(actual.provenance, oracle.provenance);
                        let mut start = 0;
                        let mut replay = Vec::new();
                        for row in actual.text.split_inclusive('\n') {
                            let end = start + row.len();
                            replay.clear();
                            assert!(
                                actual
                                    .paragraph
                                    .layout
                                    .replay_window(start..end, &mut replay),
                                "source {source:?}, row {row:?}, width {width}, plain {plain}, drawers {drawers}"
                            );
                            let mut expected = Vec::new();
                            provenance::compose(
                                &mut expected,
                                &[Run {
                                    kind: Kind::Copied,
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
                        for _ in 0..2 {
                            actual.render(&request).unwrap();
                        }
                        let (_, allocations) = crate::alloc_count::count_allocations(|| {
                            actual.render(&request).unwrap();
                        });
                        assert_eq!(
                            allocations, 0,
                            "source {source:?}, width {width}, color {color}, plain {plain}, drawers {drawers}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn hidden_only_blank_recipes_do_not_create_visible_anchors() {
    use super::super::{
        conversion::Facts,
        provenance::{Kind, Run},
    };
    let source = "Body\nsecret";
    let folds = Folds::new();
    let mut actual = super::FusedImpl::<true, true> {
        conversions: Some((std::sync::Arc::new(Facts::default()), 41)),
        ..Default::default()
    };
    actual.render(&input("Body\n", 54, false, &folds)).unwrap();
    let blank = actual.text.len();
    actual.line_provenance.clear();
    actual.line_provenance.push(Run {
        kind: Kind::Hidden,
        rendered: 0..0,
        source: 5..11,
    });
    actual.push_blank_row(source, 1, 54);
    let mut replay = Vec::new();
    assert!(
        actual
            .paragraph
            .layout
            .replay_window(blank..blank + 1, &mut replay)
    );
    assert_eq!(
        replay,
        [Run {
            kind: Kind::Hidden,
            rendered: blank..blank,
            source: 5..11
        }]
    );

    let whitespace_source = "Body\n[[file:x][ ]]\nNext\n";
    actual
        .render(&input(whitespace_source, 54, false, &folds))
        .unwrap();
    let whitespace_row = actual.text.find("\n\n").unwrap() + 1;
    replay.clear();
    assert!(
        actual
            .paragraph
            .layout
            .replay_window(whitespace_row..whitespace_row + 1, &mut replay)
    );
    assert!(!replay.is_empty());
    assert!(replay.iter().all(|run| run.kind == Kind::Hidden));
    assert!(replay.iter().any(|run| run.source == (15..16)));
    actual.render(&input("Body\n", 54, false, &folds)).unwrap();
    actual.line_provenance.clear();
    actual.line_provenance.push(Run {
        kind: Kind::Hidden,
        rendered: 0..0,
        source: 5..11,
    });
    actual.push_blank_row(source, 1, 54);

    // The same writer refuses an invalid empty producer proof and leaves
    // all previously admitted rows intact.
    let checkpoint = actual.paragraph.layout.checkpoint();
    let start = actual.text.len();
    actual.line_provenance.clear();
    actual.line_provenance.push(Run {
        kind: Kind::Copied,
        rendered: 0..0,
        source: source.len() + 1..source.len() + 1,
    });
    actual.push_blank_row(source, 3, 54);
    assert!(
        !actual
            .paragraph
            .layout
            .replay_window(start..start + 1, &mut Vec::new())
    );
    actual.paragraph.layout.rollback(checkpoint);
    replay.clear();
    assert!(
        actual
            .paragraph
            .layout
            .replay_window(blank..blank + 1, &mut replay)
    );
    assert!(replay.iter().all(|run| run.kind == Kind::Hidden));
}

/// The `--plain` render of `source`: no colour, plain decorations, and
/// source blocks rendered as they are printed.
fn plain_input<'a>(source: &'a str, width: usize, folded: &'a Folds) -> RenderInput<'a> {
    RenderInput {
        theme: crate::tui::faces::current(),
        highlight_source_blocks: true,
        layout: layout().with_decorations(Decorations::Plain),
        ..input(source, width, false, folded)
    }
}

#[test]
fn formatted_recipes_replay_the_raw_producer_oracle() {
    use crate::render::{
        conversion::{Facts, Layout},
        provenance::{self, Kind, Run},
    };
    fn verify(text: &str, oracle: &[Run], layout: &Layout, shift: usize) {
        let mut start = 0;
        for row in text.split_inclusive('\n') {
            let end = start + row.len();
            let mut replay = Vec::new();
            if layout.replay_window(shift + start..shift + end, &mut replay) {
                let mut expected = Vec::new();
                provenance::compose(
                    &mut expected,
                    &[Run {
                        kind: Kind::Copied,
                        rendered: start..end,
                        source: start..end,
                    }],
                    oracle,
                );
                // A blank anchor at the next row's start belongs to that
                // row, while generic clipping includes both endpoints.
                expected.retain(|run| run.rendered.start < end);
                for run in &mut expected {
                    run.rendered.start += shift;
                    run.rendered.end += shift;
                }
                assert_eq!(replay, expected, "row {row:?}");
            } else {
                assert!(row.trim().is_empty(), "missing formatted row {row:?}");
            }
            start = end;
        }
    }
    fn verify_shared_blank_rows(
        source: &str,
        text: &str,
        source_rows: &[Option<usize>],
        layout: &Layout,
        shift: usize,
        producer: &str,
    ) {
        // These physical source rows are emitted by the shown drawer and
        // center writer respectively, rather than document separators.
        for (source_line, anchored) in [(4, false), (10, true)] {
            // The reference loop emits drawer blanks through its earlier
            // generic blank-line branch, outside this producer batch.
            if !anchored && producer == "reference" {
                continue;
            }
            let source_byte = source
                .split_inclusive('\n')
                .take(source_line - 1)
                .map(str::len)
                .sum::<usize>();
            let mut start = shift;
            let mut found = false;
            for (row_index, row) in text.split_inclusive('\n').enumerate() {
                if source_rows[row_index] == Some(source_line) {
                    assert!(!found, "shared blank source row must be emitted once");
                    found = true;
                    assert!(row.trim().is_empty());
                    let mut replay = Vec::new();
                    assert!(
                        layout.replay_window(start..start + row.len(), &mut replay),
                        "missing {producer} shared blank recipe for source line {source_line}, shift {shift}, row {row:?}"
                    );
                    if anchored {
                        assert!(
                            replay.iter().any(|run| {
                                run.kind == Kind::Copied
                                    && run.rendered == (start..start)
                                    && run.source == (source_byte..source_byte)
                            }),
                            "center blank recipe must retain its copied source anchor"
                        );
                    } else {
                        assert!(
                            replay.is_empty(),
                            "source-free drawer blank retains decoration-only recipe"
                        );
                    }
                }
                start += row.len();
            }
            assert!(
                found,
                "shared blank source line {source_line} must be emitted"
            );
        }
    }
    let source = "* TODO *heading* with long words and\ttabs in title :tag:\n:NOTES:\ninside drawer *words*\twith tabs\n\n:END:\n# direct comment *words*\twith tabs\nparagraph after direct text.\n#+begin_center\ncenter *words* and\ttabs\n\n#+end_center\nparagraph after center text.\n";
    let facts = std::sync::Arc::new(Facts::default());
    let mut leased = super::FusedImpl::<true, true> {
        conversions: Some((facts.clone(), 41)),
        ..Default::default()
    };
    for folded in [false, true] {
        let mut folds = Folds::new();
        if folded {
            folds.insert(0);
        }
        for width in [100, 54, 18] {
            for color in [false, true] {
                for plain in [false, true] {
                    let request = RenderInput {
                        theme: crate::tui::faces::current(),
                        show_drawers: true,
                        layout: layout().with_decorations(if plain {
                            Decorations::Plain
                        } else {
                            Decorations::Terminal
                        }),
                        ..input(source, width, color, &folds)
                    };
                    let mut oracle = super::FusedImpl::<true, true>::default();
                    oracle.render(&request).unwrap();
                    leased.render(&request).unwrap();
                    assert_eq!(leased.text, oracle.text);
                    assert_eq!(leased.provenance, oracle.provenance);
                    verify(
                        &leased.text,
                        &oracle.provenance,
                        &leased.paragraph.layout,
                        0,
                    );
                    if !folded {
                        verify_shared_blank_rows(
                            source,
                            &leased.text,
                            &leased.first_lines,
                            &leased.paragraph.layout,
                            0,
                            "fused",
                        );
                    }
                    let oracle =
                        crate::render::render_reference_with_policy::<true, true>(&request, None);
                    let mut reference = crate::render::render_reference_with_policy::<true, true>(
                        &request,
                        Some((facts.clone(), 41)),
                    );
                    assert_eq!(reference.text, oracle.text);
                    assert_eq!(reference.provenance, oracle.provenance);
                    verify(
                        &reference.text,
                        &oracle.provenance,
                        &reference.conversion_layout,
                        0,
                    );
                    if !folded {
                        verify_shared_blank_rows(
                            source,
                            &reference.text,
                            &reference.source_first_lines,
                            &reference.conversion_layout,
                            0,
                            "reference",
                        );
                    }
                    reference.shift_position_layout(9);
                    assert!(
                        !reference
                            .conversion_layout
                            .replay_window(0..9, &mut Vec::new())
                    );
                    verify(
                        &reference.text,
                        &oracle.provenance,
                        &reference.conversion_layout,
                        9,
                    );
                    if !folded {
                        verify_shared_blank_rows(
                            source,
                            &reference.text,
                            &reference.source_first_lines,
                            &reference.conversion_layout,
                            9,
                            "reference",
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn formatted_recipes_reuse_warm_geometry_without_allocations() {
    let source = "* TODO Heading\twith long long words and more title words\n:NOTES:\ninside *drawer*\tand long long drawer words\n\n:END:\n# direct\tcomment with long long words\nparagraph after formatted text.\n#+begin_center\ncenter *words* and\ttabs and long long words\n\n#+end_center\nparagraph after centered text.\n- list item continuation words\n  more words\n";
    let folds = Folds::new();
    let mut renderer = crate::render::PositionRenderer::default();
    renderer.set_conversion_facts(
        std::sync::Arc::new(crate::render::conversion::Facts::default()),
        41,
    );
    let mut out = RenderOutput::default();
    for _ in 0..3 {
        for width in [100, 54, 18] {
            renderer.render(
                &RenderInput {
                    theme: crate::tui::faces::current(),
                    show_drawers: true,
                    ..input(source, width, true, &folds)
                },
                &mut out,
            );
        }
    }
    let ((), allocations) = crate::alloc_count::count_allocations(|| {
        for width in [100, 54, 18, 100] {
            renderer.render(
                &RenderInput {
                    theme: crate::tui::faces::current(),
                    show_drawers: true,
                    ..input(source, width, true, &folds)
                },
                &mut out,
            );
        }
    });
    assert!(out.fallback.is_none());
    assert_eq!(allocations, 0);
}

#[test]
fn rejected_table_row_discards_canonical_layout_replay() {
    use crate::render::{conversion::Facts, provenance::Kind};
    let source = "| *visible* | other |\n";
    let folds = Folds::new();
    let mut mapped = super::FusedImpl::<true, true> {
        conversions: Some((std::sync::Arc::new(Facts::default()), 0)),
        ..super::FusedImpl::<true, true>::default()
    };
    let checkpoint = mapped.paragraph.layout.checkpoint();
    mapped.render(&input(source, 54, true, &folds)).unwrap();
    let mut replay = Vec::new();
    mapped
        .paragraph
        .layout
        .positions_window(0..mapped.text.len(), &mut replay);
    assert!(replay.iter().any(|run| run.kind.has_source()));
    let omitted = mapped
        .provenance
        .iter()
        .position(|run| run.kind == Kind::Decoration && !run.rendered.is_empty())
        .unwrap();
    mapped.provenance.remove(omitted);
    let visible = mapped.text.clone();
    assert!(!mapped.paragraph.layout.admit_row(
        &mapped.text,
        &mut mapped.provenance,
        0..mapped.text.len(),
        0,
        checkpoint,
        source,
    ));
    assert!(mapped.provenance.is_empty());
    replay.clear();
    mapped
        .paragraph
        .layout
        .positions_window(0..mapped.text.len(), &mut replay);
    assert!(replay.is_empty());
    assert_eq!(mapped.text, visible);
}

#[test]
fn structured_table_and_block_rows_are_fully_classified_before_admission() {
    use crate::render::{conversion::Conversion, provenance::Kind};
    let folds = Folds::new();
    for source in [
        "| *first* | [[https://hidden.example][long linked cell words]] |\n|---------+--------------------------------------------------|\n| 123 | other cell words |\n",
        "#+begin_SRC RuSt\n\twide 界 content that wraps near the frame edge\n,* quoted\n\n#+end_SRC\n",
    ] {
        for width in [100, 54, 24] {
            for color in [false, true] {
                let request = input(source, width, color, &folds);
                let mut mapped = super::FusedImpl::<true, true>::default();
                let mut unmapped = super::FusedImpl::<false>::default();
                mapped.render(&request).unwrap();
                unmapped.render(&request).unwrap();
                assert_eq!(mapped.text, unmapped.text);
                let mut production = super::FusedImpl::<true>::default();
                production.render(&request).unwrap();
                assert_eq!(production.text, mapped.text);
                assert_eq!(production.first_lines, mapped.first_lines);
                assert_eq!(production.last_lines, mapped.last_lines);
                assert_eq!(production.drawn, mapped.drawn);
                let audit_source: Vec<_> = mapped
                    .provenance
                    .iter()
                    .filter(|run| run.kind.has_source())
                    .collect();
                let production_source: Vec<_> = production.provenance.iter().collect();
                assert_eq!(production_source, audit_source);
                assert!(
                    production
                        .provenance
                        .iter()
                        .all(|run| run.kind.has_source())
                );
                let mut start = 0;
                for row in mapped.text.split_inclusive('\n') {
                    let end = start + row.len();
                    assert!(
                        Conversion::validates_window(
                            &mapped.text,
                            &mapped.provenance,
                            start..end,
                            source,
                            0,
                        ),
                        "unclassified row {row:?}"
                    );
                    start = end;
                }
                assert!(
                    mapped
                        .provenance
                        .iter()
                        .any(|run| run.kind == Kind::Decoration)
                );
                assert!(
                    mapped
                        .provenance
                        .iter()
                        .filter(|run| !run.kind.has_source())
                        .all(|run| run.source.is_empty())
                );
                if color {
                    assert!(
                        mapped
                            .provenance
                            .iter()
                            .any(|run| run.kind == Kind::Appearance)
                    );
                }
                if source.contains('\t') {
                    let tab = source.find('\t').unwrap();
                    assert!(
                        mapped.provenance.iter().any(
                            |run| run.kind == Kind::Replacement && run.source == (tab..tab + 1)
                        )
                    );
                    assert!(
                        !mapped
                            .provenance
                            .iter()
                            .any(|run| run.kind == Kind::Copied && run.source.contains(&tab))
                    );
                }
                // Removing real emitted chrome leaves the visible bytes
                // intact, but no row may retain cursor authority afterward.
                let row_end = mapped.text.find('\n').unwrap() + 1;
                let first = mapped
                    .provenance
                    .iter()
                    .position(|run| run.kind == Kind::Decoration && !run.rendered.is_empty())
                    .unwrap();
                let mut incomplete = mapped.provenance.clone();
                incomplete.remove(first);
                let shown = mapped.text.clone();
                assert!(!Conversion::admit_row(
                    &mapped.text,
                    &mut incomplete,
                    0..row_end,
                    0,
                    source,
                    0
                ));
                assert!(incomplete.is_empty());
                assert_eq!(mapped.text, shown);
            }
        }
    }
}

#[test]
fn literal_block_and_plain_rows_replay_exact_producer_proof() {
    use crate::render::{
        conversion::Facts,
        provenance::{self, Kind, Run},
    };
    let source = "* Section\n#+begin_example\nplain 界 e\u{301} words words words words words\nabcdefghijk\tZ\n\n              ,* edge words words words\n,* quoted words words words words\n#+end_example\nFollowing paragraph.\n";
    let content_start = source.find("plain 界").unwrap();
    let content_end = source.find("#+end_example").unwrap();
    for width in [100, 54, 18] {
        for color in [false, true] {
            for plain in [false, true] {
                for folded in [false, true] {
                    let mut folds = Folds::new();
                    if folded {
                        folds.set(source.find("#+begin_example").unwrap(), Some(Fold::Block));
                    }
                    let mut request = input(source, width, color, &folds);
                    if plain {
                        request.layout.decorations = Decorations::Plain;
                    }
                    let mut actual = super::FusedImpl::<true, true> {
                        conversions: Some((std::sync::Arc::new(Facts::default()), 41)),
                        ..Default::default()
                    };
                    let mut oracle = super::FusedImpl::<true, true>::default();
                    actual.render(&request).unwrap();
                    oracle.render(&request).unwrap();
                    assert_eq!(actual.text, oracle.text);
                    assert_eq!(actual.provenance, oracle.provenance);
                    let mut start = 0;
                    for row in actual.text.split_inclusive('\n') {
                        let end = start + row.len();
                        let mut expected = Vec::new();
                        provenance::compose(
                            &mut expected,
                            &[Run {
                                kind: Kind::Copied,
                                rendered: start..end,
                                source: start..end,
                            }],
                            &oracle.provenance[..oracle
                                .provenance
                                .partition_point(|run| run.rendered.start < end)],
                        );
                        expected.retain(|run| run.kind.has_source());
                        let body = expected.iter().any(|run| {
                            content_start <= run.source.start && run.source.start < content_end
                        });
                        let plain_marker = plain
                            && expected.iter().any(|run| {
                                run.source
                                    .contains(&source.find("#+begin_example").unwrap())
                                    || run.source.contains(&content_end)
                            });
                        if body || plain_marker {
                            let mut replay = Vec::new();
                            let admitted = actual
                                .paragraph
                                .layout
                                .replay_window(start..end, &mut replay);
                            assert!(admitted, "width {width}, plain {plain}, row {row:?}");
                            assert_eq!(
                                replay, expected,
                                "width {width}, plain {plain}, row {row:?}"
                            );
                        }
                        start = end;
                    }
                }
            }
        }
    }
}

#[test]
fn complete_block_rows_replay_headers_frames_and_following_text() {
    use crate::render::{
        conversion::Facts,
        provenance::{self, Kind, Run},
    };
    for source in [
        "* Heading\n#+BEGIN_SRC extraordinarily-long-language\nbody 界\n#+END_SRC\nFollowing paragraph.\n",
        "* Heading\n#+begin_EXAMPLE qualifier\nbody\n#+end_example\nFollowing paragraph.\n",
    ] {
        for width in [100, 54, 18, 8] {
            for color in [false, true] {
                for plain in [false, true] {
                    for folded in [false, true] {
                        let mut folds = Folds::new();
                        if folded {
                            folds.set(source.find("#+").unwrap(), Some(Fold::Block));
                        }
                        let mut request = input(source, width, color, &folds);
                        if plain {
                            request.layout.decorations = Decorations::Plain;
                        }
                        let mut actual = super::FusedImpl::<true, true> {
                            conversions: Some((std::sync::Arc::new(Facts::default()), 41)),
                            ..Default::default()
                        };
                        let mut oracle = super::FusedImpl::<true, true>::default();
                        actual.render(&request).unwrap();
                        oracle.render(&request).unwrap();
                        assert_eq!(actual.text, oracle.text);
                        assert_eq!(actual.provenance, oracle.provenance);
                        let mut start = 0;
                        for row in actual.text.split_inclusive('\n') {
                            let end = start + row.len();
                            let mut expected = Vec::new();
                            provenance::compose(
                                &mut expected,
                                &[Run {
                                    kind: Kind::Copied,
                                    rendered: start..end,
                                    source: start..end,
                                }],
                                &oracle.provenance[..oracle
                                    .provenance
                                    .partition_point(|run| run.rendered.start < end)],
                            );
                            expected.retain(|run| run.kind.has_source());
                            let mut replay = Vec::new();
                            assert!(
                                actual
                                    .paragraph
                                    .layout
                                    .replay_window(start..end, &mut replay),
                                "width {width}, plain {plain}, folded {folded}, row {row:?}"
                            );
                            assert_eq!(
                                replay, expected,
                                "width {width}, plain {plain}, folded {folded}, row {row:?}"
                            );
                            start = end;
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn complete_block_recipes_reuse_warm_width_and_fold_layouts() {
    use crate::render::conversion::Facts;
    let source = "* Heading\n#+begin_EXAMPLE extraordinarily-long-qualifier\nbody 界 words words words words\n#+end_example\nFollowing paragraph.\n";
    let mut folded = Folds::new();
    folded.set(source.find("#+").unwrap(), Some(Fold::Block));
    let unfolded = Folds::new();
    for color in [false, true] {
        for plain in [false, true] {
            let mut actual = super::FusedImpl::<true, true> {
                conversions: Some((std::sync::Arc::new(Facts::default()), 41)),
                ..Default::default()
            };
            for _ in 0..2 {
                for width in [100, 54, 18, 8] {
                    for folds in [&unfolded, &folded] {
                        let mut request = input(source, width, color, folds);
                        if plain {
                            request.layout.decorations = Decorations::Plain;
                        }
                        actual.render(&request).unwrap();
                    }
                }
            }
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                for width in [100, 54, 18, 8] {
                    for folds in [&unfolded, &folded] {
                        let mut request = input(source, width, color, folds);
                        if plain {
                            request.layout.decorations = Decorations::Plain;
                        }
                        actual.render(&request).unwrap();
                    }
                }
            });
            assert_eq!(allocations, 0, "color {color}, plain {plain}");
            let mut replay = Vec::new();
            actual
                .paragraph
                .layout
                .positions_window(0..actual.text.len(), &mut replay);
            let (_, replay_allocations) = crate::alloc_count::count_allocations(|| {
                for _ in 0..8 {
                    let mut start = 0;
                    for row in actual.text.split_inclusive('\n') {
                        replay.clear();
                        assert!(
                            actual
                                .paragraph
                                .layout
                                .replay_window(start..start + row.len(), &mut replay)
                        );
                        start += row.len();
                    }
                }
            });
            assert_eq!(replay_allocations, 0);
        }
    }
}

#[test]
fn warm_literal_block_recipes_do_not_allocate() {
    use crate::render::conversion::Facts;
    let source = "#+begin_example\nplain 界 words words words words words\nabcdefghijk\tZ\n\n              ,* edge words words\n,* quoted comma\n#+end_example\n";
    let folds = Folds::new();
    for plain in [false, true] {
        let mut actual = super::FusedImpl::<true, true> {
            conversions: Some((std::sync::Arc::new(Facts::default()), 41)),
            ..Default::default()
        };
        let mut oracle = super::FusedImpl::<true, true>::default();
        for _ in 0..2 {
            for width in [100, 54, 18] {
                let mut request = input(source, width, true, &folds);
                if plain {
                    request.layout.decorations = Decorations::Plain;
                }
                actual.render(&request).unwrap();
                oracle.render(&request).unwrap();
            }
        }
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for width in [100, 54, 18] {
                let mut request = input(source, width, true, &folds);
                if plain {
                    request.layout.decorations = Decorations::Plain;
                }
                actual.render(&request).unwrap();
            }
        });
        assert_eq!(allocations, 0, "plain {plain}");
        assert_eq!(actual.text, oracle.text);
    }
}

/// A document of the covered subset: headings with keywords, priorities
/// and tags, drawers, keywords, paragraphs of emphasis, code, verbatim,
/// links and bare URLs, lists with checkboxes and continuation lines,
/// description items, comments, fixed width lines and blocks.
fn covered(sections: usize) -> String {
    let mut text = String::from("#+title: Covered\n#+TODO: TODO NEXT | DONE\n\n");
    let words = [
        "*bold words*",
        "=verbatim.rs=",
        "~code()~",
        "[[https://example.org/a][a link]]",
        "[[*Section 3][section link]]",
        "https://example.com/x?q=1",
        "/home/user/path/file.org",
        "_under_",
        "+strike+",
        "plain",
        "words",
        "`tick`",
        "[1/3]",
        "*a [[x][y]] b*",
        "[[x][=code= label]]",
    ];
    for index in 0..sections {
        let level = 1 + index % 4;
        let keyword = ["", "TODO ", "DONE ", "NEXT "][index % 4];
        let tags = ["", "  :tag:", "  :a:b:"][index % 3];
        let _ = writeln!(
            text,
            "{} {keyword}[#A] Section {index} with *bold* and ~code~{tags}",
            "*".repeat(level)
        );
        text.push_str(":PROPERTIES:\n:ID: x\n:END:\n");
        for line in 0..6 {
            for word in 0..12 {
                text.push_str(words[(index * 7 + line * 5 + word * 3) % words.len()]);
                text.push(' ');
            }
            text.push('\n');
        }
        text.push_str("\n- [ ] first item with *bold\n  across* lines and =v=\n");
        text.push_str("+ second :: described item ~c~\n1. third item\n\n");
        text.push_str("# a comment line\n: fixed width *x*\n  indented text line\n\n");
        text.push_str("A <<target>> and <<<radio>>> here.\n\n");
        text.push_str("- outer item with a long line of words that wraps at narrow widths\n");
        text.push_str("  - nested item of the outer one, also long enough to wrap around\n");
        text.push_str("    continuation of the nested item\n  back in the outer item\n\n");
        let _ = writeln!(
            text,
            "| Key | Value | Count |\n|-----+-------+-------|\n| *a* | {} | 12.5 |\n\
                 | [[https://example.org/long/path][a long link label]] | =v= ~c~ | 3 |\n",
            "wrapping cell words ".repeat(index % 5)
        );
        let _ = writeln!(
            text,
            "#+begin_src rust\nfn f() {{}}\n\tlet x = \"{}\";\n,* quoted\n#+end_src\n",
            "long ".repeat(index % 30)
        );
    }
    text
}

fn assert_parity(source: &str, width: usize, color: bool, folds: &Folds) {
    let expected = render_reference(&input(source, width, color, folds));
    let mut fused = Fused::default();
    fused
        .render(&input(source, width, color, folds))
        .expect("covered");
    assert_eq!(fused.text, expected.text, "width {width} color {color}");
    assert_eq!(fused.first_lines, expected.source_first_lines);
    assert_eq!(fused.last_lines, expected.source_lines);
    assert_eq!(fused.headings.len(), expected.headings.len());
    for (fused, expected) in fused.headings.iter().zip(&expected.headings) {
        assert_eq!(
            (fused.row, fused.offset, fused.level),
            (expected.row, expected.offset, expected.level)
        );
        assert_eq!(&source[fused.title.0..fused.title.1], expected.title);
    }
    assert_eq!(fused.code_blocks.len(), expected.code_blocks.len());
}

#[test]
fn code_block_before_the_first_heading_keeps_reference_spans() {
    let source = "#+title: T\n\nText.\n\n#+begin_src sh\n# c\nx\n#+end_src\n";
    let folds = Folds::new();
    for width in [100, 54] {
        let expected = render_reference(&input(source, width, true, &folds));
        let mut fused = Fused::default();
        fused
            .render(&input(source, width, true, &folds))
            .expect("covered");
        let spans = |blocks: &[crate::render::CodeBlockSpan]| {
            blocks
                .iter()
                .map(|b| (b.start_row, b.end_row, b.start_byte, b.end_byte, b.indent))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            spans(&fused.code_blocks),
            spans(&expected.code_blocks),
            "width {width}"
        );
    }
}

#[test]
fn centered_rows_keep_complete_proof_and_exact_visible_source_positions() {
    use crate::render::{conversion::Conversion, provenance::Kind};
    let source = "#+begin_center\ntabs:\tend\nUnicode λ界 *bold words* [[https://hidden.example][linked words]] wrapping tail\n\n| First | Second |\n|-------+--------|\n| tableword | other |\n#+end_center\n";
    let document = crate::document::OutlineDocument::from_source(
        &crate::mode::ORG_MODE,
        source,
        Path::new("center.org"),
    );
    let folds = Folds::new();
    for (width, check_tab_endpoints) in [(100, true), (54, true), (18, false)] {
        for color in [false, true] {
            for plain in [false, true] {
                let mut request = input(source, width, color, &folds);
                if plain {
                    request.layout.decorations = Decorations::Plain;
                }
                let mut audit = super::FusedImpl::<true, true>::default();
                audit.render(&request).unwrap();
                let mut production = super::FusedImpl::<true>::default();
                production.render(&request).unwrap();
                let mut reference =
                    crate::render::render_reference_with_policy::<true, true>(&request, None);
                assert_eq!(audit.text, production.text);
                assert_eq!(audit.text, reference.text);
                assert_eq!(audit.first_lines, reference.source_first_lines);
                assert_eq!(audit.last_lines, reference.source_lines);
                let source_runs: Vec<_> = audit
                    .provenance
                    .iter()
                    .filter(|run| run.kind.has_source())
                    .collect();
                assert_eq!(
                    source_runs,
                    production.provenance.iter().collect::<Vec<_>>()
                );
                let mut start = 0;
                for row in audit.text.split_inclusive('\n') {
                    let end = start + row.len();
                    assert!(
                        Conversion::validates_window(
                            &audit.text,
                            &audit.provenance,
                            start..end,
                            source,
                            0
                        ),
                        "width={width} plain={plain} row={row:?}"
                    );
                    start = end;
                }
                assert!(
                    audit
                        .provenance
                        .iter()
                        .any(|run| run.kind == Kind::Copied && run.rendered.is_empty())
                );
                let mut painted = RenderOutput::default();
                production.move_into(source, &mut painted);
                painted.index_rows();
                painted.bind_positions(&document, 0);
                reference.index_rows();
                reference.bind_positions(&document, 0);
                for (row, text) in painted.plain_rows().enumerate() {
                    assert_eq!(text, reference.plain_row(row));
                    for (byte, _) in text.char_indices() {
                        assert_eq!(
                            painted.position_at_plain_byte(&document, 0, row, byte),
                            reference.position_at_plain_byte(&document, 0, row, byte),
                            "row={row}, byte={byte}"
                        );
                    }
                }
                // Centered rows retain their existing raw tab bytes,
                // including plain placement without centered padding.
                if check_tab_endpoints {
                    let (row, text) = painted
                        .plain_rows()
                        .enumerate()
                        .find(|(_, text)| text.contains("tabs:"))
                        .unwrap();
                    let first = text.find("tabs:").unwrap() + "tabs:".len();
                    let tab_cells = 1;
                    assert_eq!(&text[first..first + tab_cells], "\t");
                    let tab = source.find('\t').unwrap();
                    for byte in first..first + tab_cells {
                        assert_eq!(
                            painted
                                .position_at_plain_byte(&document, 0, row, byte)
                                .unwrap()
                                .byte(),
                            tab
                        );
                    }
                    assert_eq!(
                        painted
                            .position_at_plain_byte(&document, 0, row, first + tab_cells)
                            .unwrap()
                            .byte(),
                        tab + 1
                    );
                }
                let first = audit
                    .provenance
                    .iter()
                    .position(|run| run.kind == Kind::Decoration && !run.rendered.is_empty())
                    .unwrap();
                audit.provenance.remove(first);
                let row_end = audit.text.find('\n').unwrap() + 1;
                let visible = audit.text.clone();
                assert!(!Conversion::admit_row(
                    &audit.text,
                    &mut audit.provenance,
                    0..row_end,
                    0,
                    source,
                    0
                ));
                assert!(audit.provenance.is_empty());
                assert_eq!(audit.text, visible);
            }
        }
    }
    let source = source.repeat(20);
    let mut renderer = crate::render::PositionRenderer::default();
    renderer.set_conversion_facts(
        std::sync::Arc::new(crate::render::conversion::Facts::default()),
        0,
    );
    let mut out = RenderOutput::default();
    for width in [100, 54, 18, 100, 54, 18] {
        renderer.render(&input(&source, width, true, &folds), &mut out);
    }
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for width in [54, 100, 18, 54] {
            renderer.render(&input(&source, width, true, &folds), &mut out);
        }
    });
    assert!(out.fallback.is_none());
    assert_eq!(allocations, 0);
}

#[test]
fn center_blocks_share_inline_and_table_layout() {
    let source = "* Center\n#+begin_center\nUnicode 漢字 with *bold* x^{12}, [[https://example.org][linked text]] and [2026-10-03].\nSecond centered line with enough words to wrap at narrow widths.\n\n| Name | Route |\n|------+-------|\n| x_{2} | [[https://example.org/second][Second link]] |\n*bold* [[https://example.org][After table]] [2026-10-03].\n| Another | x^{2} |\nFinal centered line.\n#+end_center\nAfter center.\n";
    let folds = Folds::default();
    for width in [100, 54, 30] {
        for color in [false, true] {
            assert_full_parity(input(source, width, color, &folds));
        }
        assert_full_parity(plain_input(source, width, &folds));
    }
}

#[test]
fn center_boundaries_and_fill_columns_match_reference() {
    let folds = Folds::new();
    for source in [
        "#+BeGiN_CeNtEr\n\n漢字 *bold words* and [[https://example.org][link]].\n\n\n#+EnD_CeNtEr\nAfter.\n",
        "#+begin_center\n*bold\nover two lines* with *nested*.\n#+end_center\n",
        "* H\n#+begin_center\n| Short | Another |\nText after table.\n#+end_center\n\n#+begin_center\nSecond center.\n#+end_center\n",
    ] {
        for width in [100, 54, 30, 12] {
            for color in [true, false] {
                let mut request = input(source, width, color, &folds);
                request.layout.fill_column = 23;
                assert_full_parity(request);
            }
            assert_full_parity(plain_input(source, width, &folds));
        }
    }
    for source in [
        "#+begin_center\n[[https://example.org][over\ntwo lines]]\n#+end_center\n",
        "#+begin_center\n[[https://example.org][First]] then [[https://example.org][over\ntwo lines]]\n#+end_center\n",
        "#+begin_center\nx^{over\ntwo lines}\n#+end_center\n",
        "#+begin_center\n:NOTES:\nx\n:END:\n#+end_center\n",
    ] {
        let mut renderer = Renderer::default();
        let mut output = RenderOutput::default();
        renderer.render(&input(source, 54, true, &folds), &mut output);
        assert!(output.fallback.is_some(), "{source:?}");
        let expected = render_reference(&input(source, 54, true, &folds));
        assert_eq!(
            pere_text::strip_ansi(&output.text),
            pere_text::strip_ansi(&expected.text)
        );
    }
}

#[test]
fn center_rerenders_allocate_nothing() {
    let source = "* H\n#+begin_center\n*Bold* 漢字 x^{12} [[https://example.org][linked text]].\n| Key | Link |\n| x_{2} | [[https://example.org][Link]] |\nAfter *table*.\n#+end_center\n".repeat(30);
    let folds = Folds::new();
    let mut renderer = Renderer::default();
    let mut output = RenderOutput::default();
    for width in [30, 54, 100, 30, 54, 100] {
        renderer.render(&input(&source, width, true, &folds), &mut output);
        assert!(output.fallback.is_none());
    }
    let ((), allocations) = crate::alloc_count::count_allocations(|| {
        for width in [100, 54, 30, 100] {
            renderer.render(&input(&source, width, true, &folds), &mut output);
        }
    });
    assert!(output.fallback.is_none());
    assert_eq!(allocations, 0);
}

#[test]
fn results_and_indented_literal_lines_keep_reference_layout() {
    let source = "* Results\n#+name: hidden\n#+RESULTS: computation\n: fixed *literal* `code` [[https://example.org][Link]]\n  : indented *literal* `code` and x^{12}\n\n- first part\\\\\n  second part\n  : literal *line*\n  :\n  #+results: result [[https://example.org][label]] `tick`\n  continuation after result\n#+begin_example\ntext\n#+end_example\n#+results: table\n| Name | Value |\n|------+-------|\n| x_{2} | 12 |\nAfter.\n";
    let folds = Folds::new();
    for width in [100, 54, 30] {
        for color in [true, false] {
            assert_full_parity(input(source, width, color, &folds));
        }
        assert_full_parity(plain_input(source, width, &folds));
    }
}

#[test]
fn numbered_continuations_preserve_fused_parity_and_warm_allocations() {
    let source = "This is the 界 *1.* item [[https://example.org/path][linked label]] after.\n\n- List begins with enough words before continuation\n  then the previous 界 2) item stays in its item.\n";
    let folds = Folds::new();
    for width in [16, 20, 54, 100] {
        let request = input(source, width, true, &folds);
        assert_full_parity(request);
    }

    let mut renderer = Renderer::default();
    let mut output = RenderOutput::default();
    for width in [16, 54] {
        // Warm the two reusable render buffers at each geometry before
        // measuring a stable same-width render path.
        for _ in 0..2 {
            renderer.render(&input(source, width, true, &folds), &mut output);
            assert!(output.fallback.is_none());
        }
        let ((), allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..8 {
                renderer.render(&input(source, width, true, &folds), &mut output);
            }
        });
        assert!(output.fallback.is_none());
        assert_eq!(allocations, 0, "width {width}");
        if width == 16 {
            let rendered = pere_text::strip_ansi(&output.text);
            assert!(rendered.contains("界 1. item"), "{rendered:?}");
            assert!(rendered.contains("previous 界 2)"), "{rendered:?}");
            assert!(rendered.contains("– List begins"), "{rendered:?}");
        }
    }
}

#[test]
fn resumed_list_paragraphs_keep_parity_and_warm_allocations() {
    let source = "* H\n- first\n short [[https://example.org][linked words]]\n- second\n\n  second paragraph one\n  second paragraph two\n- block\n  #+begin_example\n  inside\n  #+end_example\n  after block one\n  after block two\n- drawer\n  :NOTE:\n  inside\n  :END:\n  after drawer one\n  after drawer two\n- parent\n  - child\n\tchild continuation\n\t- nested\n\t  nested continuation\n  parent resume one\n  parent resume two\n";
    let folds = Folds::new();
    let document = crate::document::OutlineDocument::from_source(
        &crate::mode::ORG_MODE,
        source,
        Path::new("lists.org"),
    );
    for width in [30, 54, 100] {
        for color in [false, true] {
            assert_full_parity(input(source, width, color, &folds));
            assert_renderer_parity(
                input(source, width, color, &folds),
                None,
                Some((&document, 1000)),
            );
        }
        assert_full_parity(plain_input(source, width, &folds));
    }
    let mut renderer = Renderer::default();
    let mut output = RenderOutput::default();
    let mut positions = crate::render::PositionRenderer::default();
    positions.set_conversion_facts(document.conversion_facts(), 0);
    positions.render(&input(source, 100, true, &folds), &mut output);
    output.index_rows();
    output.bind_positions(&document, 0);
    for fragment in [
        "short",
        "linked words",
        "second paragraph two",
        "after block two",
        "after drawer two",
        "parent resume two",
    ] {
        let (row, text) = output
            .plain_rows()
            .enumerate()
            .find(|(_, text)| text.contains(fragment))
            .unwrap();
        let byte = text.find(fragment).unwrap();
        assert_eq!(
            output
                .position_at_plain_byte(&document, 0, row, byte)
                .unwrap()
                .byte(),
            source.find(fragment).unwrap(),
            "{fragment}"
        );
    }
    let mut output = RenderOutput::default();
    for _ in 0..2 {
        renderer.render(&input(source, 54, true, &folds), &mut output);
    }
    let ((), allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..8 {
            renderer.render(&input(source, 54, true, &folds), &mut output);
        }
    });
    assert!(output.fallback.is_none());
    assert_eq!(allocations, 0);
}

#[test]
fn metadata_literal_and_hard_break_boundaries_match_reference() {
    let folds = Folds::new();
    for source in [
        "#+ReSuLtS: [[https://example.org][typed]] *bold* x^{2} `code`\n\n: literal\n\t: tabbed `literal`\nAfter.\n",
        "* H\n#+results:\n  : indented\n: fixed\n\n- first *bold* part\\\\\n  next part\n\nParagraph *bold*\\\\\nNext line.\n",
    ] {
        for width in [100, 54, 30] {
            for color in [true, false] {
                assert_full_parity(input(source, width, color, &folds));
            }
            assert_full_parity(plain_input(source, width, &folds));
        }
    }
}

#[test]
fn metadata_and_literal_rerenders_allocate_nothing() {
    let source = "* H\n#+RESULTS: [[https://example.org][typed label]] `typed`\n: fixed *typed*\n  : indented `typed`\n\nParagraph with *bold*\\\\\nSecond line.\n".repeat(40);
    let folds = Folds::new();
    let mut renderer = Renderer::default();
    let mut output = RenderOutput::default();
    for width in [30, 54, 100, 30, 54, 100] {
        renderer.render(&input(&source, width, true, &folds), &mut output);
        assert!(output.fallback.is_none());
    }
    let ((), allocations) = crate::alloc_count::count_allocations(|| {
        for width in [100, 54, 30, 100] {
            renderer.render(&input(&source, width, true, &folds), &mut output);
        }
    });
    assert!(output.fallback.is_none());
    assert_eq!(allocations, 0);
}

#[test]
fn item_and_block_folds_keep_reference_rows_styles_and_hits() {
    let source = "* H\n- *First* [[https://example.org][linked item]]\n  hidden \\alpha and nested text\n  - child\n    child body\n- Second\n  own body\n\n#+begin_src rust\nfn hidden() {}\n#+end_src\n#+begin_quote\nHidden quote.\n#+end_quote\nAfter [[https://example.org/after][after link]].\n";
    let mut folds = Folds::new();
    for needle in ["- *First*", "#+begin_src", "#+begin_quote"] {
        let at = source.find(needle).unwrap();
        folds.set(
            at,
            Some(if needle.starts_with('-') {
                Fold::Subtree
            } else {
                Fold::Block
            }),
        );
    }
    for width in [100, 54, 30] {
        for color in [true, false] {
            assert_full_parity(input(source, width, color, &folds));
        }
        assert_full_parity(plain_input(source, width, &folds));
    }
}

#[test]
fn nested_and_empty_item_fold_boundaries_match_reference() {
    let source = "* H\n- Empty\n- Parent\n  own body\n  - Child [[https://example.org][link]]\n    child body 漢字\n  - Sibling\n    sibling body\n\n- Last\n  last body\n\n\nAfter list.\n#+begin_example\nwide 漢字 example\n#+end_example\n";
    for needle in [
        "- Empty",
        "- Parent",
        "- Child",
        "- Last",
        "#+begin_example",
    ] {
        let mut folds = Folds::new();
        folds.set(
            source.find(needle).unwrap(),
            Some(if needle.starts_with("#+") {
                Fold::Block
            } else {
                Fold::Subtree
            }),
        );
        for width in [100, 54, 30, 12] {
            for color in [true, false] {
                assert_full_parity(input(source, width, color, &folds));
            }
            assert_full_parity(plain_input(source, width, &folds));
        }
    }
}

#[test]
fn item_and_block_fold_rerenders_allocate_nothing() {
    let mut source = String::from("* H\n");
    source.push_str(&"- Item [[https://example.org][link]]\n  hidden body\n  - Child\n    hidden nested body\n- After\n  visible body\n".repeat(128));
    source.push_str("#+begin_src rust\nfn hidden() {}\n#+end_src\n");
    let mut folds = Folds::new();
    for (at, _) in source.match_indices("- Item") {
        folds.set(at, Some(Fold::Subtree));
    }
    for (at, _) in source.match_indices("#+begin_src") {
        folds.set(at, Some(Fold::Block));
    }
    assert_full_parity(input(&source, 100, true, &folds));
    assert_full_parity(input(&source, 54, false, &folds));
    assert_full_parity(plain_input(&source, 30, &folds));
    let mut renderer = Renderer::default();
    let mut output = RenderOutput::default();
    for width in [30, 54, 100, 30, 54, 100] {
        renderer.render(&input(&source, width, true, &folds), &mut output);
        assert!(output.fallback.is_none());
    }
    let ((), allocations) = crate::alloc_count::count_allocations(|| {
        for width in [100, 54, 30, 100] {
            renderer.render(&input(&source, width, true, &folds), &mut output);
        }
    });
    assert!(output.fallback.is_none());
    assert_eq!(allocations, 0);
}

#[test]
fn raw_macro_and_snippet_objects_keep_reference_semantics() {
    let source = "* H {{{title}}} @@html:<b>typed</b>@@\nMacro {{{name_2(*bold* x^{2} \\alpha [2026-10-03])}}} and @@latex:x^{2} *bold*@@ stay typed.\n{{{name(`code` [[https://example.org][label]])}}} @@html:`code` [[https://example.org/second][Second]]@@\n*outside* {{{name(*inside*)}}} *bold*\n- {{{item(one,two)}}} and @@html:漢字@@\n| {{{cell(*typed*)}}} | @@html:`code`@@ |\nScript x^{ {{{name(*typed*)}}} } and [[https://example.org/label][{{{name(*typed*)}}}]].\n";
    let folds = Folds::new();
    for width in [100, 54, 30] {
        for color in [true, false] {
            assert_full_parity(input(source, width, color, &folds));
        }
        assert_full_parity(plain_input(source, width, &folds));
    }
}

#[test]
fn raw_object_boundaries_follow_pinned_orgize_grammar() {
    let folds = Folds::new();
    for source in [
        "{{{Name-2_3}}}tail {{{name(漢字, a(b), \\alpha)}}} trailing }}}.\n",
        "@@1-x:漢字\t*raw*@@tail @@html:@@ @.\n",
        "`before {{{name(`inside`)}}} after` and {{{name(*raw*)}}}.\n",
        "* H {{{Name(x)}}}\n- {{{name( )}}}\n| @@html:*raw*@@ | {{{name(a,b)}}} |\n",
    ] {
        for width in [100, 54, 30] {
            for color in [true, false] {
                assert_full_parity(input(source, width, color, &folds));
            }
            assert_full_parity(plain_input(source, width, &folds));
        }
    }
    let deep = format!("{}x{}\n", "{{{name(".repeat(128), ")}}}".repeat(128));
    assert_full_parity(input(&deep, 54, true, &folds));
    for source in [
        "{{{_invalid(*bold*)}}}\n",
        "{{{name(unclosed)}}\n",
        "{{{name(over\ntwo lines)}}}\n",
        "@@invalid_name:*bold*@@\n",
        "@@@@.\n",
        "@@html:unclosed\n",
        "@@html:over\ntwo lines@@\n",
        "*outside {{{name(*inside*)}}} bold*\n",
        "@@latex:$x^{2}$@@\n",
    ] {
        let request = input(source, 54, true, &folds);
        let mut renderer = Renderer::default();
        let mut actual = RenderOutput::default();
        renderer.render(&request, &mut actual);
        assert!(actual.fallback.is_some(), "{source:?}");
        let expected = render_reference(&request);
        assert_eq!(
            pere_text::strip_ansi(&actual.text),
            pere_text::strip_ansi(&expected.text)
        );
        assert_eq!(actual.source_lines, expected.source_lines);
    }
}

#[test]
fn raw_object_rerenders_allocate_nothing() {
    let source = "* {{{title}}}\n{{{name(*bold* x^{2} \\alpha `typed`)}}} @@html:漢字 *typed*@@ [[https://example.org][link]].\n| {{{name(x)}}} | @@html:*typed*@@ |\n".repeat(40);
    let folds = Folds::new();
    let mut renderer = Renderer::default();
    let mut output = RenderOutput::default();
    for width in [30, 54, 100, 30, 54, 100] {
        renderer.render(&input(&source, width, true, &folds), &mut output);
        assert!(output.fallback.is_none());
    }
    let ((), allocations) = crate::alloc_count::count_allocations(|| {
        for width in [100, 54, 30, 100] {
            renderer.render(&input(&source, width, true, &folds), &mut output);
        }
    });
    assert!(output.fallback.is_none());
    assert_eq!(allocations, 0);
}

#[test]
fn inline_babel_objects_keep_reference_semantics() {
    let source = "* H src_Rust{*typed* x^{2}} call_name(漢字)\nInline src_C[:exports code]{`typed` \\alpha [2026-10-03]} and call_square[:results output](4)[:results html].\ncall_(*typed*) call_name with spaces(漢字\targ) src_漢字{} src_C{{first}tail.\n- src_xml{<tag>text</tag>} and call_fn([[https://example.org][Link]])\n| src_C{*raw*} | call_fn(`raw`) |\n*outside* src_C{*inside*} *bold* and `before src_C{`typed`} after`.\n";
    let folds = Folds::new();
    for width in [100, 54, 30] {
        for color in [true, false] {
            assert_full_parity(input(source, width, color, &folds));
        }
        assert_full_parity(plain_input(source, width, &folds));
    }
    for source in [
        "src_[:exports code]{body}\n",
        "src_C[unclosed{body}\n",
        "src_C{over\ntwo lines}\n",
        "call_fn[unclosed(arg)\n",
        "call_fn(over\ntwo lines)\n",
        "call_fn(arg)[unclosed\n",
        "*outside src_C{*inside*} bold*\n",
        "src_C{$math$}\n",
    ] {
        let request = input(source, 54, true, &folds);
        let mut renderer = Renderer::default();
        let mut actual = RenderOutput::default();
        renderer.render(&request, &mut actual);
        assert!(actual.fallback.is_some(), "{source:?}");
        let expected = render_reference(&request);
        assert_eq!(
            pere_text::strip_ansi(&actual.text),
            pere_text::strip_ansi(&expected.text)
        );
        assert_eq!(actual.source_lines, expected.source_lines);
    }
}

#[test]
fn inline_babel_rerenders_allocate_nothing() {
    let source = "* H src_C{*typed*}\ncall_square[:results output](漢字)[:results html] src_C{`raw` \\alpha x^{2}}.\n| src_C{body} | call_name([[https://example.org][Link]]) |\n".repeat(40);
    let folds = Folds::new();
    let mut renderer = Renderer::default();
    let mut output = RenderOutput::default();
    for width in [30, 54, 100, 30, 54, 100] {
        renderer.render(&input(&source, width, true, &folds), &mut output);
        assert!(output.fallback.is_none(), "{:?}", output.fallback);
    }
    let ((), allocations) = crate::alloc_count::count_allocations(|| {
        for width in [100, 54, 30, 100] {
            renderer.render(&input(&source, width, true, &folds), &mut output);
        }
    });
    assert!(output.fallback.is_none(), "{:?}", output.fallback);
    assert_eq!(allocations, 0);
}

#[test]
fn footnote_objects_and_definitions_keep_reference_semantics() {
    let source = "* H [fn:heading]\nText [fn:word_1] and [fn::inline *bold* x^{2} [2026-10-03] [[https://example.org][Link]]] [fn:outer:[fn:inner:漢字]].\nInline [fn::`typed`] and [fn:] empty label.\n[fn:word_1] Raw *bold* `typed` \\alpha [2026-10-03] [[https://example.org/definition][Definition]]\nContinuation *bold* and `code`.\n\n- Item [fn:a:definition *bold*]\n| [fn:a] | [fn::inline *bold*] |\n";
    let folds = Folds::new();
    for width in [100, 54, 30] {
        for color in [true, false] {
            assert_full_parity(input(source, width, color, &folds));
        }
        assert_full_parity(plain_input(source, width, &folds));
    }
}

#[test]
fn footnote_boundaries_and_warm_rerenders() {
    let folds = Folds::new();
    for source in [
        "[fn:empty]\n\n[fn:word_1] Raw *bold* `typed`.\n[fn:OTHER-2] second\n",
        "  [fn:indented] raw *typed* and `typed`\n",
        "Text [fn::] [fn:a:] [fn:1:漢字\t[nested]] and [fn::[fn:a:deep]].\n",
        "*bold [fn:a:inside]* and ~[fn:a:literal]~ [[https://example.org][[fn:x:label]]].\n",
    ] {
        for width in [100, 54, 30] {
            for color in [true, false] {
                assert_full_parity(input(source, width, color, &folds));
            }
            assert_full_parity(plain_input(source, width, &folds));
        }
    }
    for source in [
        "Text [fn:invalid?label]\n",
        "Text [fn::unclosed\n",
        "Text [fn::over\ntwo lines]\n",
    ] {
        let mut renderer = Renderer::default();
        let mut output = RenderOutput::default();
        renderer.render(&input(source, 54, true, &folds), &mut output);
        assert!(output.fallback.is_some());
    }
    let source = "* H [fn:a]\nText [fn::inline *bold* x^{2} [[https://example.org][Link]]].\n[fn:a] raw *typed* `typed`\nContinuation *bold*.\n".repeat(40);
    let mut renderer = Renderer::default();
    let mut output = RenderOutput::default();
    for width in [30, 54, 100, 30, 54, 100] {
        renderer.render(&input(&source, width, true, &folds), &mut output);
        assert!(output.fallback.is_none(), "{:?}", output.fallback);
    }
    let ((), allocations) = crate::alloc_count::count_allocations(|| {
        for width in [100, 54, 30, 100] {
            renderer.render(&input(&source, width, true, &folds), &mut output);
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn shown_drawers_and_metadata_keep_reference_semantics() {
    let source = "#+title: *Typed metadata*\n* COMMENT meta\n:PROPERTIES:\n:EMPTY:\n:ID: value [[https://example.org][Link]] [2026-10-03] tail\n:END:\nSecret *bold*.\n* meta\n#+caption: `typed` [[https://example.org][Typed link]]\nBody.\n* H\n:properties:\n:EMPTY:\n:VALUE: 漢字 and <2026-10-03> tail\n:END:\n:LOGBOOK:\nCLOCK: [2026-10-03]--[2026-10-04] => 1:00\n- State \"DONE\" from \"TODO\" [2026-10-03]\n:END:\n:NOTES:\nGeneric *typed* `typed` [[https://example.org/notes][Notes]]\n:END:\nBody after drawers.\n";
    for folded in [false, true] {
        let mut folds = Folds::new();
        if folded {
            for opener in [":PROPERTIES:", ":properties:", ":LOGBOOK:", ":NOTES:"] {
                folds.set(source.find(opener).unwrap(), Some(Fold::Drawer));
            }
        }
        for width in [100, 54, 30] {
            for color in [true, false] {
                let mut request = input(source, width, color, &folds);
                request.show_drawers = true;
                assert_full_parity(request);
            }
            let mut request = plain_input(source, width, &folds);
            request.show_drawers = true;
            assert_full_parity(request);
        }
    }
}

#[test]
fn drawer_rows_use_allocated_width_independent_of_fill_column() {
    let source = format!("* H\n:PROPERTIES:\n:VALUE: {}\n:END:\n", "word ".repeat(30));
    let folds = Folds::new();
    for fill_column in [80, 32] {
        let mut request = input(&source, 100, true, &folds);
        request.show_drawers = true;
        request.layout = request.layout.with_fill_column(fill_column);

        assert_full_parity(request);

        let mut fused = Fused::default();
        fused.render(&request).expect("drawer is covered");
        let plain = pere_text::strip_ansi(&fused.text);
        let first_value_row = plain
            .lines()
            .find(|row| row.contains(":VALUE:"))
            .expect("drawer value row");
        let first_row_words = first_value_row
            .split_whitespace()
            .filter(|word| *word == "word")
            .count();
        assert_eq!(
            first_row_words, 18,
            "fill column {fill_column}: {first_value_row:?}"
        );
    }
}

#[test]
fn visibility_and_heading_settings_keep_reference_semantics() {
    let source = "#+TODO: OPEN(o) HOLD(h) | CLOSED(c)\n#+title: *typed*\n* OPEN [#A] 漢字 *bold* [fn:heading] :tag:\n:NOTES:\nCLOCK: [2026-10-03] literal\n[2026-10-03 nonsense] [[https://example.org][Link]] tail\n:END:\n** HOLD Child\nBody.\n* CLOSED Done\n* COMMENT λ Hidden *bold*\nSecret.\n* meta\nBookkeeping.\n";
    let folds = Folds::new();
    for shown in [false, true] {
        for numbers in [false, true] {
            for markers in [
                super::super::KeywordMarkers::Off,
                super::super::KeywordMarkers::Complement,
                super::super::KeywordMarkers::Replace,
            ] {
                for width in [100, 54, 30] {
                    for color in [true, false] {
                        let mut request = input(source, width, color, &folds);
                        request.show_drawers = shown;
                        request.layout.headings.level_numbers = numbers;
                        request.layout.headings.keyword_markers = markers;
                        assert_full_parity(request);
                        request.layout = request
                            .layout
                            .with_decorations(super::super::Decorations::Plain);
                        assert_full_parity(request);
                    }
                }
            }
        }
    }
}

#[test]
fn shown_drawer_rerenders_allocate_nothing() {
    let source = "* H\n:PROPERTIES:\n:EMPTY:\n:LINK: [[https://example.org][Link]] [2026-10-03] tail\n:END:\n:LOGBOOK:\nCLOCK: [2026-10-03] => 1:00\n:END:\n:NOTES:\nGeneric 漢字 *typed*\n:END:\nBody.\n".repeat(40);
    let mut folds = Folds::new();
    for (at, _) in source.match_indices(":LOGBOOK:") {
        folds.set(at, Some(Fold::Drawer));
    }
    let mut renderer = Renderer::default();
    let mut output = RenderOutput::default();
    for width in [30, 54, 100, 30, 54, 100] {
        let mut request = input(&source, width, true, &folds);
        request.show_drawers = true;
        renderer.render(&request, &mut output);
        assert!(output.fallback.is_none(), "{:?}", output.fallback);
    }
    let ((), allocations) = crate::alloc_count::count_allocations(|| {
        for width in [100, 54, 30, 100] {
            let mut request = input(&source, width, true, &folds);
            request.show_drawers = true;
            renderer.render(&request, &mut output);
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn drawer_boundaries_keep_reference_layout_and_faces() {
    let folds = Folds::new();
    for source in [
        "* H\n  :properties:\n  :EMPTY:\n\t:KEY: [[https://example.org][漢字 link]] <2026-10-03> tail\n  :end:\nText *bold* after.\n",
        ":NOTES:\n*raw* `raw` x^{2} \\alpha\nCLOCK: [2026-10-03] => 1:00\n:END:\n\n#+caption: *typed*\n  #+not-a-keyword: `typed`\n* H\n",
        "* H\n:PROPERTIES:\n:EMPTY:\nInvalid raw key and [2026-10-03]\n:END:\n",
        "* H\n:NOTES:\nUnclosed *bold*\n* Next\n:END:\n",
    ] {
        for width in [100, 54, 30, 12] {
            for color in [true, false] {
                let mut request = input(source, width, color, &folds);
                request.show_drawers = true;
                assert_full_parity(request);
            }
            let mut request = plain_input(source, width, &folds);
            request.show_drawers = true;
            assert_full_parity(request);
        }
    }
}

#[test]
fn nested_drawer_fold_context_keeps_reference_fallback() {
    let source = "* H\n:NOTES:\n- typed item\n  hidden nested body\n:END:\nBody.\n";
    let mut folds = Folds::new();
    folds.set(source.find("- typed").unwrap(), Some(Fold::Subtree));
    let mut request = input(source, 54, true, &folds);
    request.show_drawers = true;
    let mut actual = RenderOutput::default();
    Renderer::default().render(&request, &mut actual);
    assert_eq!(
        actual.fallback.map(|reason| reason.what),
        Some("fold inside drawer")
    );
    let expected = render_reference(&request);
    assert_eq!(
        pere_text::strip_ansi(&actual.text),
        pere_text::strip_ansi(&expected.text)
    );
    assert_eq!(actual.source_lines, expected.source_lines);
}

#[test]
fn nested_clock_blocks_match_reference() {
    for kind in ["quote", "center", "src", "example", "verse"] {
        for clock in [
            "CLOCK: [2026-10-03]",
            "CLOCK: [2026-10-03] => 1:00",
            "CLOCK: [2026-10-03] => 1:00\nclosing= later",
            "CLOCK: [2026-10-03] => 1:00\nno closer\nclosing= too late",
            "  CLOCK: <2026-10-03 09:00>\r",
            "CLOCK:[2026-10-03] =>123:456",
            "CLOCK: [2026-10-03] trailing",
            "clock: [2026-10-03]",
        ] {
            let source = format!(
                "* H\nBefore [[https://before.example][before]].\n#+begin_{kind}\nFirst line.\n{clock}\n\nAfter λ界.\n#+end_{kind}\nTail [[https://after.example][after]].\n"
            );
            for folded in [false, true] {
                let mut folds = Folds::new();
                if folded {
                    if kind == "center" {
                        folds.set(0, Some(Fold::Subtree));
                    } else {
                        folds.set(source.find("#+begin_").unwrap(), Some(Fold::Block));
                    }
                }
                for shown in [false, true] {
                    for width in [100, 54, 30] {
                        for color in [false, true] {
                            let mut request = input(&source, width, color, &folds);
                            request.show_drawers = shown;
                            assert_full_parity(request);
                            request.layout = request
                                .layout
                                .with_decorations(super::super::Decorations::Plain);
                            assert_full_parity(request);
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn nested_clock_rerenders_allocate_nothing() {
    let source = "* H\nBefore [[https://before.example][before]].\n#+begin_quote\nFirst.\nCLOCK: [2026-10-03]\n\nAfter.\n#+end_quote\n#+begin_center\nCLOCK: [2026-10-03] => 1:00\nclosing= later\nCLOCK:[2026-10-03] =>123:456\n\nAfter λ界.\n#+end_center\nTail [[https://after.example][after]].\n".repeat(30);
    let folds = Folds::new();
    let mut renderer = Renderer::default();
    let mut output = RenderOutput::default();
    for shown in [false, true] {
        for width in [100, 54, 30, 100] {
            let mut request = input(&source, width, true, &folds);
            request.show_drawers = shown;
            renderer.render(&request, &mut output);
            assert!(output.fallback.is_none(), "{:?}", output.fallback);
        }
    }
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for shown in [false, true] {
            for width in [100, 54, 30, 100] {
                let mut request = input(&source, width, true, &folds);
                request.show_drawers = shown;
                renderer.render(&request, &mut output);
                assert!(output.fallback.is_none());
            }
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn diary_and_clock_objects_keep_reference_semantics() {
    let source = "* H <%%(diary-float t 4 2)>\nOpaque <%%(*typed* `typed` x^{2})> and <%%()> [[https://example.org][Link]].\nCLOCK: [2026-10-03 Sat 09:15]\n\nClock next paragraph.\n CLOCK: <2026-10-03 09:15-10:15>\nCLOCK:[2026-10-03] =>123:456\nNext paragraph.\nCLOCK: [2026-10-03] => 1:00\nclosing= later\nCLOCK: [2026-10-03 +1w]--[2026-10-04] => 2:00\nclosing=\n\n* Next\nBody.\n";
    let folds = Folds::new();
    for shown in [false, true] {
        for width in [100, 54, 30] {
            for color in [true, false] {
                let mut request = input(source, width, color, &folds);
                request.show_drawers = shown;
                assert_full_parity(request);
                request.layout = request
                    .layout
                    .with_decorations(super::super::Decorations::Plain);
                assert_full_parity(request);
            }
        }
    }
}

#[test]
fn clock_element_boundaries_and_warm_temporal_rerenders() {
    let folds = Folds::new();
    for source in [
        "* H\nCLOCK: [2026-10-03]\n\nBody.\n",
        "CLOCK:[2026-10-03]=>123:456\n\nBody.\n",
        "CLOCK: [2026-10-03] => 1:00\nclosing= later\n\nBody.\n",
        "CLOCK: [2026-10-03] => 1:00\nno closer\nclosing= too late\n",
        "CLOCK: [2026-10-03]\r\n\r\nBody.\r\n",
        "* H\n  CLOCK: <2026-10-03 10:00>\n\nBody.\n",
        "Before CLOCK\nCLOCK: [2026-10-03]\nAfter.\n",
        "<%%(*typed* [[https://example.org][Link]])>\n",
    ] {
        for shown in [false, true] {
            for width in [100, 54, 30] {
                for color in [true, false] {
                    let mut request = input(source, width, color, &folds);
                    request.show_drawers = shown;
                    assert_full_parity(request);
                    request.layout = request
                        .layout
                        .with_decorations(super::super::Decorations::Plain);
                    assert_full_parity(request);
                }
            }
        }
    }
    let source = "* H\nCLOCK: [2026-10-03]\n\n<%%(*typed* `typed` x^{2})> Body.\nCLOCK:[2026-10-03] =>123:456\n\nCLOCK: [2026-10-03] => 1:00\nclosing= later\n".repeat(40);
    let mut renderer = Renderer::default();
    let mut output = RenderOutput::default();
    for width in [30, 54, 100, 30, 54, 100] {
        let mut request = input(&source, width, true, &folds);
        request.show_drawers = true;
        renderer.render(&request, &mut output);
        assert!(output.fallback.is_none(), "{:?}", output.fallback);
    }
    let ((), allocations) = crate::alloc_count::count_allocations(|| {
        for shown in [false, true] {
            for width in [100, 54, 30, 100] {
                let mut request = input(&source, width, true, &folds);
                request.show_drawers = shown;
                renderer.render(&request, &mut output);
            }
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn temporal_boundaries_preserve_raw_scope_and_masking() {
    let folds = Folds::new();
    for source in [
        "* Diary <%%(漢字\t*typed*)>\n`<%%(literal)>` ~<%%(literal)>~ =<%%(literal)>= and [[https://example.org][<%%(label)>]].\n- <%%(item)>\n| <%%(cell)> | text |\n",
        "CLOCK: [2026-10-03] => 1:00\n=too close=\n",
        "CLOCK: [2026-10-03] => 1:00\n\nclosing= outside second newline\n",
        "CLOCK: [2026-10-03] => 1:00\nclosing=\n",
        "CLOCK: [2026-10-03] => 1:00\nclosing=",
        "* H\nCLOCK: [2026-10-03 水曜日 09:00 ++1w -2d]\n\nBody.\n",
        "CLOCK: [2026-10-03] => 1:00\n- item closing=\n",
        "Text CLOCK: [2026-10-03]\nCLOCK: [2026-10-03] trailing\nclock: [2026-10-03]\n",
    ] {
        for shown in [false, true] {
            for width in [100, 54, 30] {
                for color in [true, false] {
                    let mut request = input(source, width, color, &folds);
                    request.show_drawers = shown;
                    assert_full_parity(request);
                    request.layout = request
                        .layout
                        .with_decorations(super::super::Decorations::Plain);
                    assert_full_parity(request);
                }
            }
        }
    }
    for source in [
        "Text <%%(missing>\n",
        "Text <%%(over\ntwo lines)>\n",
        "Text <%%(x) >\n",
        "*outer <%%(*inside*)> bold*\n",
    ] {
        let request = input(source, 54, true, &folds);
        let mut actual = RenderOutput::default();
        Renderer::default().render(&request, &mut actual);
        assert!(actual.fallback.is_some(), "{source:?}");
        assert_eq!(
            pere_text::strip_ansi(&actual.text),
            pere_text::strip_ansi(&render_reference(&request).text)
        );
    }
}

fn assert_full_parity(request: RenderInput<'_>) {
    assert_renderer_parity(request, None, None);
}

/// Full public-renderer parity also applies when the fused pass refuses.
fn assert_renderer_parity(
    request: RenderInput<'_>,
    refusal: Option<&str>,
    bounded: Option<(&crate::document::OutlineDocument, usize)>,
) {
    use crate::render::PositionRenderer;
    let mut renderer = PositionRenderer::default();
    if let Some((document, _)) = bounded {
        renderer.set_conversion_facts(document.conversion_facts(), 0);
    }
    let mut expected = if bounded.is_some() {
        let mut output = RenderOutput::default();
        renderer.render(&request, &mut output);
        output
    } else {
        render_reference(&request)
    };
    if bounded.is_some() && refusal.is_some() {
        assert_eq!(
            expected.fallback.as_ref().map(|fallback| fallback.what),
            refusal
        );
    }
    let mut actual = RenderOutput::default();
    renderer.render_with_budget(&request, &mut actual, bounded.map(|(_, limit)| limit));
    if bounded.is_none() {
        assert_eq!(
            actual.fallback.as_ref().map(|fallback| fallback.what),
            refusal,
            "source {:?}",
            request.source
        );
    }
    if let Some((document, _)) = bounded {
        actual.bind_positions(document, 0);
        expected.bind_positions(document, 0);
    }
    actual.index_rows();
    expected.index_rows();
    let rows = bounded.map_or(expected.row_count(), |(_, limit)| {
        limit.min(expected.row_count())
    });
    assert_eq!(actual.row_count(), rows, "source {:?}", request.source);
    assert_eq!(
        actual.source_first_lines,
        expected.source_first_lines[..rows]
    );
    assert_eq!(actual.source_lines, expected.source_lines[..rows]);
    if bounded.is_none() {
        assert_eq!(actual.drawn, expected.drawn);
    }
    for row in 0..rows {
        let text = expected.plain_row(row);
        assert_eq!(
            actual.plain_row(row),
            text,
            "source {:?} row {row}",
            request.source
        );
        assert_eq!(
            crate::render::tests::drawer_face_chars(actual.row(row)),
            crate::render::tests::drawer_face_chars(expected.row(row)),
            "row {row}"
        );
        assert_eq!(actual.links_on(row), expected.links_on(row));
        if let Some((document, _)) = bounded {
            for byte in text
                .char_indices()
                .map(|(byte, _)| byte)
                .chain([text.len()])
            {
                assert_eq!(
                    actual.position_at_plain_byte(document, 0, row, byte),
                    expected.position_at_plain_byte(document, 0, row, byte),
                    "row {row} byte {byte}"
                );
            }
        }
    }
    let headings = expected
        .headings
        .iter()
        .filter(|heading| heading.row < rows)
        .collect::<Vec<_>>();
    assert_eq!(actual.headings.len(), headings.len());
    for (a, b) in actual.headings.iter().zip(headings) {
        assert_eq!(
            (a.row, a.offset, a.level, &a.title),
            (b.row, b.offset, b.level, &b.title)
        );
    }
    let blocks = expected
        .code_blocks
        .iter()
        .filter(|block| block.start_row < rows)
        .collect::<Vec<_>>();
    assert_eq!(actual.code_blocks.len(), blocks.len());
    for (a, b) in actual.code_blocks.iter().zip(blocks) {
        assert_eq!(
            (a.start_row, a.end_row, a.start_byte, a.end_byte, a.indent),
            (
                b.start_row,
                b.end_row.min(rows),
                b.start_byte,
                b.end_byte,
                b.indent
            )
        );
        if bounded.is_some() && a.end_row - a.start_row > 1 {
            let mut actual_cache =
                crate::render::CodeHighlightCache::new(request.source, *a, request.width);
            let mut expected_cache =
                crate::render::CodeHighlightCache::new(request.source, *b, request.width);
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
            for row in 0..a.end_row - a.start_row {
                loop {
                    let actual = actual_cache.line(request.source, row).map(str::to_owned);
                    let expected = expected_cache.line(request.source, row).map(str::to_owned);
                    if let (Some(actual), Some(expected)) = (actual, expected) {
                        assert_eq!(actual, expected, "highlight row {row}");
                        break;
                    }
                    assert!(
                        std::time::Instant::now() < deadline,
                        "highlight cache settled"
                    );
                    std::thread::yield_now();
                }
            }
        }
    }
}

#[test]
fn multiline_link_descriptions_refuse_explicitly_and_keep_complete_fallback_parity() {
    let sources = [
        "Before [[file:x][the large print\nbenchmark]] after.\n",
        "* Links\nBefore [[https://example.invalid/first][*styled* 漢字\n  label with =code=]] after [[https://example.invalid/second][second]].\n\n** Next\n#+begin_example\nplain example\n#+end_example\n",
        "* List\n- Before [[file:x][first\n  indented λ label]] after.\n\n* Next\nBody.\n",
        "Before [[file:x][\n  empty first fragment]] after.\n",
    ];
    for source in sources {
        let opener = source.find("[[").unwrap();
        for width in [100, 54, 30] {
            for (color, plain) in [(true, false), (false, false), (false, true)] {
                let folds = Folds::new();
                let request = if plain {
                    plain_input(source, width, &folds)
                } else {
                    input(source, width, color, &folds)
                };
                let refused = Fused::default().render(&request).unwrap_err();
                assert_eq!(refused.what, "multiline link description", "{source}");
                assert_eq!(refused.offset, Some(opener), "{source}");
                assert_renderer_parity(request, Some("multiline link description"), None);
            }
        }
    }
}

#[test]
fn single_line_links_and_multiline_literal_examples_keep_their_boundaries() {
    let sources = [
        (
            "Before [[file:x][the large print benchmark]] after.\n",
            None,
        ),
        (
            "* Literal links\n#+begin_example\n[[file:x][the large print\nbenchmark]]\n#+end_example\n\n#+begin_src org\n[[file:y][literal\nlabel]]\n#+end_src\n",
            Some("link or target in a block"),
        ),
    ];
    for (source, decorated_refusal) in sources {
        for width in [100, 54, 30] {
            for (color, plain) in [(true, false), (false, false), (false, true)] {
                let folds = Folds::new();
                let request = if plain {
                    plain_input(source, width, &folds)
                } else {
                    input(source, width, color, &folds)
                };
                assert_renderer_parity(request, if plain { None } else { decorated_refusal }, None);
            }
        }
    }
}

#[test]
fn text_before_the_first_heading_starts_at_column_zero_on_both_paths() {
    let source = "#+title: Notes\n\nPreamble paragraph.\n\n- first item\n- second item\n\n| a | b |\n|---+---|\n| 1 | 2 |\n\n#+begin_quote\nquoted\n#+end_quote\n\n* Heading\nBody under heading.\n";
    let folds = Folds::new();
    let request = input(source, 40, false, &folds);
    assert_full_parity(request);
    let mut fused = RenderOutput::default();
    Renderer::default().render(&request, &mut fused);
    assert!(fused.fallback.is_none());
    let reference = render_reference(&request);
    // The table keeps its two-column gutter, where wrapped rows draw
    // their sigil; the block box and the list start at column zero.
    let expected = concat!(
        "Preamble paragraph.\n",
        "\n",
        "– first item\n",
        "– second item\n",
        "\n",
        "  │ a │ b │\n",
        "  ├───┼───┤\n",
        "  │ 1 │ 2 │\n",
        "\n",
        "╭─ quote ──────────────────────────────╮\n",
        "│ quoted                               │\n",
        "╰──────────────────────────────────────╯\n",
        "\n",
        "{1} Heading\n",
        "  Body under heading.\n",
    );
    let expected = crate::render::with_bullets(expected);
    for text in [&fused.text, &reference.text] {
        let shown = pere_text::strip_ansi(text);
        assert_eq!(shown, expected);
    }
}

#[test]
fn framed_org_quote_continuations_have_one_space_after_the_sigil() {
    let source = "#+begin_quote\nThis long quote has enough words to wrap at desktop width and at phone width and at the narrower forty column terminal while every continuation keeps a single separating space before its next word.\n#+end_quote\n";
    let folds = Folds::new();
    for width in [100, 54, 40] {
        for color in [false, true] {
            let request = input(source, width, color, &folds);
            assert_full_parity(request);
            let rendered = render_reference(&request);
            let text = pere_text::strip_ansi(&rendered.text);
            let continuation_rows: Vec<_> =
                text.lines().filter(|line| line.contains('↪')).collect();
            assert!(!continuation_rows.is_empty(), "width {width}: {text}");
            for line in continuation_rows {
                let after_sigil = &line[line.find('↪').unwrap() + '↪'.len_utf8()..];
                assert_eq!(after_sigil.chars().next(), Some(' '), "{width}: {line:?}");
                assert_ne!(after_sigil.chars().nth(1), Some(' '), "{width}: {line:?}");
            }
        }
    }
}

#[test]
fn calendar_timestamps_keep_reference_styles_rows_and_hits() {
    let dates = [
        "<2026-10-03>",
        "[2026-10-03 Sat]",
        "<2026-10-03 土 09:15>",
        "[2026-10-03 09:15-10:45 ++2w --3d]",
        "<2026-10-03 Sat +1w .+2d -3h>",
        "[2026-10-03]--[2026-10-04 Sun 12:30 +1m]",
        "<2026-10-03 Sat 09:15>--<2026-10-04 12:30>",
        "<2026-10-03\tSat\t09:15\t+1y\t>",
        "[2026-10-03 09:15-10:45]--[2026-10-04]",
    ];
    for date in dates {
        let table_date = date.replace('\t', " ");
        let source = format!(
            "* Date {date} and [[https://example.org/heading][heading]]\n\
                A *bold {date} tail* before [[https://example.org/date][{date} label]] with wrapping words and né.\n\
                ~{date} code~ and ={date} verbatim= plus /italic {date} tail/.\n\n\
                - Item {date} then [[https://example.org/item][item link]]\n\n\
                | Date | Link |\n|------+------|\n| {table_date} | [[https://example.org/table][wrapped table link]] |\n\n\
                #+begin_src rust\n// {date} literal\n#+end_src\n"
        );
        for width in [100, 54, 30] {
            for (color, plain) in [(true, false), (false, false), (false, true)] {
                let folds = Folds::new();
                let request = if plain {
                    RenderInput {
                        theme: crate::tui::faces::current(),
                        highlight_source_blocks: false,
                        ..plain_input(&source, width, &folds)
                    }
                } else {
                    input(&source, width, color, &folds)
                };
                assert_full_parity(request);
            }
        }
    }
}

#[test]
fn calendar_planning_lines_keep_reference_paragraph_and_drawer_boundaries() {
    for planning in [
        "SCHEDULED: <2026-10-03 Sat>",
        "  DEADLINE: <2026-10-03 09:15 ++1w> CLOSED: [2026-10-03 10:45]",
        "CLOSED:[2026-10-03]SCHEDULED:<2026-10-04>\t",
    ] {
        let source = format!(
            "* Task\n{planning}\n:PROPERTIES:\n:ID: task\n:END:\nFirst paragraph with [[https://example.org][a link]]\ncontinued here.\n\n** Next\n{planning}\nTail\n"
        );
        for width in [100, 54, 30] {
            for color in [false, true] {
                assert_parity(&source, width, color, &Folds::new());
            }
            let folds = Folds::new();
            let request = plain_input(&source, width, &folds);
            let mut fused = Fused::default();
            fused.render(&request).expect("covered planning");
            let expected = render_reference(&request);
            assert_eq!(fused.text, expected.text);
            assert_eq!(fused.first_lines, expected.source_first_lines);
            assert_eq!(fused.last_lines, expected.source_lines);
            assert_eq!(fused.drawn, expected.drawn);
        }
    }
}

#[test]
fn calendar_timestamp_rerenders_allocate_nothing() {
    let source = "* Date <2026-10-03 Sat>\nSCHEDULED: <2026-10-04 +1w>\nA [2026-10-03 09:15-10:45 +1w --2d] and \
            [[https://example.org][<2026-10-04> date]] wrapped words.\n"
        .repeat(40);
    let folds = Folds::new();
    let mut renderer = Renderer::default();
    let mut out = RenderOutput::default();
    for width in [30, 54, 100, 30, 54, 100] {
        renderer.render(&input(&source, width, true, &folds), &mut out);
        assert!(out.fallback.is_none());
    }
    let ((), allocations) = crate::alloc_count::count_allocations(|| {
        for width in [100, 54, 30, 100] {
            renderer.render(&input(&source, width, true, &folds), &mut out);
        }
    });
    assert!(out.fallback.is_none());
    assert_eq!(allocations, 0);
}

#[test]
fn malformed_calendar_and_diary_forms_keep_fallback() {
    for date in [
        "[2026-10-03 ??? +x]",
        "<2026-10-03 9:15>",
        "[2026-10-03]--[broken]",
        "<%%(diary-float t 4 2>",
    ] {
        let source = format!("* Date\n{date}\n");
        let folds = Folds::new();
        let request = input(&source, 54, true, &folds);
        let mut renderer = Renderer::default();
        let mut actual = RenderOutput::default();
        renderer.render(&request, &mut actual);
        assert!(actual.fallback.is_some(), "{date}");
        assert_eq!(actual.text, render_reference(&request).text);
    }
}

#[test]
fn braced_scripts_keep_reference_styles_rows_and_hits() {
    for script in [
        "x_{12}",
        "y^{2}",
        "e^{-i}",
        "z^{Q}",
        "v_{漢}",
        "x^{*bold*}",
        "x_{[[https://example.org/script][a link]]}",
        "x^{y_{2}}",
        "x_{{nested}}",
        "x^{}",
        "x_{<2026-10-03>}",
        "x_1 and bare^{2}",
        "*bold*^{2}",
        "^{} and _{start}",
    ] {
        let styled = if script.contains('*') {
            format!("outer {script} tail")
        } else {
            format!("*outer {script} tail*")
        };
        let label = if script.contains("[[") {
            "x_{Q}"
        } else {
            script
        };
        let source = format!(
            "* Heading {script} tail\nA {styled} and [[https://example.org][{label} label]] plus ~{script} code~.\n\n- Item {script} wrapping words at narrow widths\n\n| Script | Link |\n|--------+------|\n| {script} | [[https://example.org/cell][wrapping cell link]] |\n\n#+begin_src rust\n// x_{{12}} literal\n#+end_src\n"
        );
        for width in [100, 54, 30] {
            for (color, plain) in [(true, false), (false, false), (false, true)] {
                let folds = Folds::new();
                let request = if plain {
                    RenderInput {
                        theme: crate::tui::faces::current(),
                        highlight_source_blocks: false,
                        ..plain_input(&source, width, &folds)
                    }
                } else {
                    input(&source, width, color, &folds)
                };
                assert_full_parity(request);
            }
        }
    }
}

#[test]
fn unproved_script_boundaries_keep_reference_fallback() {
    for source in [
        "* H\nx_{unclosed\n",
        "* H\nx_{one\ntwo}\n",
        "* H\nA *outer x^{*bold*} tail*\n",
        "* H\nx_{\\alpha}\n",
    ] {
        let folds = Folds::new();
        let request = input(source, 54, true, &folds);
        let mut renderer = Renderer::default();
        let mut actual = RenderOutput::default();
        renderer.render(&request, &mut actual);
        assert!(actual.fallback.is_some(), "{source}");
        assert_eq!(
            pere_text::strip_ansi(&actual.text),
            pere_text::strip_ansi(&render_reference(&request).text)
        );
    }
    let source = format!("x{}2{}", "^{".repeat(100), "}".repeat(100));
    let folds = Folds::new();
    let mut fused = Fused::default();
    assert_eq!(
        fused
            .render(&input(&source, 54, true, &folds))
            .unwrap_err()
            .what,
        "script nested too deep"
    );
}

#[test]
fn braced_script_rerenders_allocate_nothing() {
    let source = "* H_{2}O with x^{Q}\nA *bold x^{2}* and x_{[[https://example.org][linked words]]} and x^{y_{2}}.\n\n| x_{12} | y^{漢} |\n".repeat(40);
    let folds = Folds::new();
    let mut renderer = Renderer::default();
    let mut output = RenderOutput::default();
    for width in [30, 54, 100, 30, 54, 100] {
        renderer.render(&input(&source, width, true, &folds), &mut output);
        assert!(output.fallback.is_none());
    }
    let ((), allocations) = crate::alloc_count::count_allocations(|| {
        for width in [100, 54, 30, 100] {
            renderer.render(&input(&source, width, true, &folds), &mut output);
        }
    });
    assert!(output.fallback.is_none());
    assert_eq!(allocations, 0);
}

#[test]
fn fused_render_matches_the_reference_on_the_covered_subset() {
    let synthetic = covered(40);
    let documents = [
        synthetic.as_str(),
        std::str::from_utf8(fixture!("notes/C46/report--source-row-cell-migration.org").1).unwrap(),
        std::str::from_utf8(fixture!("tests/fixtures/render/fused-covered-card.org").1).unwrap(),
    ];
    for source in documents {
        for width in [100, 54, 30, 12] {
            for color in [true, false] {
                assert_parity(source, width, color, &Folds::new());
            }
        }
    }
}

#[test]
fn plain_render_matches_the_reference_and_has_no_decorations() {
    let synthetic = covered(40);
    let documents = [
        synthetic.as_str(),
        "* A\n:PROPERTIES:\n:CUSTOM_ID: here\n:END:\nSee [[#here]] and [[#here][the *spot*]] \
             and [[file:x.org]].\n** B\n*** C\n- item\n  more\n  - nested\n    deeper\n\
             | a | bb |\n|---+----|\n| long cell text | c |\n",
        std::str::from_utf8(fixture!("notes/C46/report--source-row-cell-migration.org").1).unwrap(),
        std::str::from_utf8(fixture!("tests/fixtures/render/fused-covered-card.org").1).unwrap(),
    ];
    for source in documents {
        for width in [100, 54, 30, 12] {
            let folds = Folds::new();
            let expected = render_reference(&plain_input(source, width, &folds));
            let mut fused = Fused::default();
            fused
                .render(&plain_input(source, width, &folds))
                .expect("covered");
            assert_eq!(fused.text, expected.text, "width {width}");
            assert_eq!(fused.first_lines, expected.source_first_lines);
            assert_eq!(fused.last_lines, expected.source_lines);
        }
    }
    let folds = Folds::new();
    let mut fused = Fused::default();
    fused
        .render(&plain_input(&synthetic, 100, &folds))
        .expect("covered");
    assert!(fused.text.contains("#+begin_src rust\n"), "{}", fused.text);
    assert!(fused.text.contains("|-"), "{}", fused.text);
}

/// Plain shows every marker whatever the theme says, in the pass and
/// the reference alike.
#[test]
fn plain_markers_are_shown_and_match_the_reference() {
    let source = "* H *b*\nUse =code= and ~cmd~ and *bold /it/* _u_ +s+.\n\
                      | *a* | =x= |\n|---+---|\n- item ~y~\n";
    for width in [100, 30] {
        let folds = Folds::new();
        let expected = render_reference(&plain_input(source, width, &folds));
        let mut fused = Fused::default();
        fused
            .render(&plain_input(source, width, &folds))
            .expect("covered");
        assert_eq!(fused.text, expected.text, "width {width}");
        assert!(
            fused
                .text
                .contains("Use =code= and ~cmd~ and *bold /it/* _u_ +s+.\n")
        );
        assert!(fused.text.contains("* H *b*\n"), "{}", fused.text);
    }
}

#[test]
fn clipped_tables_match_reference_at_structural_boundaries() {
    let source = "* H\n| 界e\u{301} | [[https://example.org][linked]] |\n|---+---|\n";
    for width in [0, 1, 9, 10, 11, 12, 18, 54, 100] {
        for color in [false, true] {
            assert_full_parity(input(source, width, color, &Folds::new()));
        }
        assert_full_parity(plain_input(source, width, &Folds::new()));
    }
}

#[test]
fn table_cells_whole_or_wrapped_match_the_reference() {
    // Cells that fit (copied whole) and cells that wrap, with styles
    // that repeat, return to an earlier one, touch, nest and link, and
    // wide characters.
    let source = "* T\n\
            | *a* *b* | =x= ~y~ =z= | 12.5 | [[https://example.org/a][a link]] |\n\
            |---------+-------------+------+-----------------------------------|\n\
            | *bold /it/ bold* | 表格 宽字符 | -3 | _u_ +s+ _u_ plain *b* _u_ |\n\
            | [[https://example.org/very/long/path][a link with a long label]] words | x | 1,000 | |\n\
            | *a*=b= | https://example.com/x?q=1 | | ~c~ ~d~ |\n";
    for width in [100, 54, 40, 30, 20, 12] {
        for color in [true, false] {
            assert_parity(source, width, color, &Folds::new());
        }
    }
}

#[test]
fn heading_folds_match_the_reference() {
    let source = covered(12);
    let headings: Vec<usize> = source
        .match_indices("\n*")
        .map(|(at, _)| at + 1)
        .filter(|at| super::heading_level(&source[*at..]).is_some())
        .collect();
    for fold in [Fold::Subtree, Fold::Body, Fold::Children] {
        let mut folds = Folds::new();
        for heading in headings.iter().step_by(3) {
            folds.set(*heading, Some(fold));
        }
        assert_parity(&source, 80, true, &folds);
    }
}

#[test]
fn whitespace_body_folds_rerender_without_allocations() {
    let source = "* Parent\n\n** Child\n \t\n*** Leaf\nBody.\n";
    let folds = Folds::to_depth(
        [
            (0, 1),
            (source.find("** Child").unwrap(), 2),
            (source.find("*** Leaf").unwrap(), 3),
        ],
        3,
        crate::folds::DepthText::Hidden,
    );
    let mut renderer = Renderer::default();
    let mut out = RenderOutput::default();
    for width in [54, 100, 54, 100] {
        renderer.render(&input(source, width, true, &folds), &mut out);
    }
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for width in [54, 100, 54, 100] {
            renderer.render(&input(source, width, true, &folds), &mut out);
        }
    });
    assert!(out.fallback.is_none());
    assert_eq!(allocations, 0);
    assert_eq!(out.headings.len(), 3);
}

#[test]
fn a_warm_rerender_does_not_allocate() {
    let source = covered(60);
    let folds = Folds::new();
    // As a window renders: with its document's keywords.
    let todo = crate::render::TodoKeywords::scan(&source).into_owned();
    let mut renderer = Renderer::default();
    let mut out = RenderOutput::default();
    // Warm both buffers the render swaps at both widths: the narrower
    // one has the most rows.
    for width in [54, 100, 54, 100] {
        renderer.render(
            &RenderInput {
                theme: crate::tui::faces::current(),
                todo: Some(&todo),
                ..input(&source, width, true, &folds)
            },
            &mut out,
        );
    }
    assert!(out.fallback.is_none());
    let first = out.text.clone();
    let rows = out.source_lines.len();
    let ((), allocations) = crate::alloc_count::count_allocations(|| {
        for width in [100, 54, 100] {
            renderer.render(
                &RenderInput {
                    theme: crate::tui::faces::current(),
                    todo: Some(&todo),
                    ..input(&source, width, true, &folds)
                },
                &mut out,
            );
        }
    });
    assert!(out.fallback.is_none());
    assert_eq!(out.text, first);
    assert_eq!(out.source_lines.len(), rows);
    assert!(rows > 1000);
    assert!(out.headings.len() > 50);
    assert_eq!(allocations, 0);
}

#[test]
fn unequal_provenance_buffers_retain_a_bounded_warm_capacity() {
    let mut fused = super::FusedImpl::<true>::default();
    let mut out = RenderOutput::default();
    fused.provenance = Vec::with_capacity(60);
    out.provenance = Vec::with_capacity(40);
    fused.move_into("", &mut out);
    assert_eq!(fused.provenance.capacity(), 60);
    assert_eq!(out.provenance.capacity(), 60);
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..32 {
            fused.move_into("", &mut out);
        }
    });
    assert_eq!(allocations, 0);
    assert_eq!(fused.provenance.capacity(), 60);
    assert_eq!(out.provenance.capacity(), 60);
}

#[test]
fn canonical_conversion_leases_and_layout_reuse_allocate_nothing_warm() {
    let source = covered(60);
    let folds = Folds::new();
    // As a window renders: with its document's keywords.
    let todo = crate::render::TodoKeywords::scan(&source).into_owned();
    let mut renderer = crate::render::PositionRenderer::default();
    renderer.set_conversion_facts(
        std::sync::Arc::new(crate::render::conversion::Facts::default()),
        0,
    );
    let mut out = RenderOutput::default();
    for width in [54, 100, 54, 100] {
        renderer.render(
            &RenderInput {
                theme: crate::tui::faces::current(),
                todo: Some(&todo),
                ..input(&source, width, true, &folds)
            },
            &mut out,
        );
    }
    assert!(out.fallback.is_none());
    let ((), allocations) = crate::alloc_count::count_allocations(|| {
        for width in [100, 54, 100] {
            renderer.render(
                &RenderInput {
                    theme: crate::tui::faces::current(),
                    todo: Some(&todo),
                    ..input(&source, width, true, &folds)
                },
                &mut out,
            );
        }
    });
    assert!(out.fallback.is_none());
    assert_eq!(allocations, 0);
}

#[test]
fn broken_org_renders_as_the_reference_does() {
    // Unclosed blocks, drawers and links, unpaired markers and stray
    // ends are text, as orgize reads them.
    let sources = [
        "* H\n#+begin_src sh\nx\n#+begin_src sh\ny\n* H2\ntext\n",
        "* H\n:NOTES:\nx\n:LOG:\ny\n* H2\n:END:\n",
        "[[a [[b *c ~d =e _f +g `h [[i][j\n",
        "* H\n:PROPERTIES:\n:ID: x\n* H2\n:END:\ntext\n",
    ];
    for source in sources {
        for width in [80, 20] {
            assert_parity(source, width, true, &Folds::new());
        }
    }
}

#[test]
fn deep_nesting_is_refused_without_overflowing_the_stack() {
    // Far deeper than the scanner follows, on a thread with a small
    // stack: markers in a row nest until the cap refuses them.
    let depth = 100_000;
    let stars = format!("x {}\n", "*".repeat(depth));
    let brackets = format!("({}x{})\n", "*(".repeat(depth), ")*".repeat(depth));
    let (stars, brackets) = std::thread::Builder::new()
        .stack_size(256 * 1024)
        .spawn(move || {
            let mut fused = Fused::default();
            let stars = fused.render(&input(&stars, 80, true, &Folds::new()));
            let brackets = fused.render(&input(&brackets, 80, true, &Folds::new()));
            (stars, brackets.is_ok())
        })
        .unwrap()
        .join()
        .unwrap();
    assert_eq!(
        stars.map_err(|refused| refused.what),
        Err("emphasis nested too deep")
    );
    assert!(brackets);
    // Nesting within the cap renders as the reference does.
    let within = format!("x {}\n", "*".repeat(40));
    assert_parity(&within, 80, true, &Folds::new());
}

#[test]
fn org_outside_the_subset_stops_the_render() {
    for source in [
        "| a | b\n",
        "text <%%(diary-float t 4 2> more\n",
        "a [2026-09-30 invalid +x] note\n",
        "costs $x$ here\n",
        "an \\alpha entity\n",
        "#+begin_center\n#+begin_quote\nx\n#+end_quote\n#+end_center\n",
        "#+begin_src markdown\n```sh\necho x\n```\n#+end_src\n",
    ] {
        let mut fused = Fused::default();
        assert!(
            fused
                .render(&input(source, 80, true, &Folds::new()))
                .is_err(),
            "{source:?}"
        );
    }
}

/// Renders each of `files` through the pass and through the reference
/// at `width`, coloured and plain, and returns the differences (text,
/// row maps, heading rows, code block spans) and the refusals, each as
/// a line naming the file.
fn corpus_parity(files: &[(String, Vec<u8>)], width: usize) -> (Vec<String>, Vec<String>) {
    let mut differences = Vec::new();
    let mut refusals = Vec::new();
    let mut fused = Fused::default();
    let folds = Folds::new();
    for (path, bytes) in files {
        let Ok(source) = std::str::from_utf8(bytes) else {
            continue;
        };
        for (color, plain) in [(true, false), (false, false), (false, true)] {
            let input = if plain {
                plain_input(source, width, &folds)
            } else {
                input(source, width, color, &folds)
            };
            if let Err(refused) = fused.render(&input) {
                if color {
                    refusals.push(format!("{path}: {} at {:?}", refused.what, refused.offset));
                }
                continue;
            }
            let expected = render_reference(&input);
            let mut out = RenderOutput::default();
            fused.move_into(source, &mut out);
            let what = if out.text != expected.text {
                let row = out
                    .text
                    .lines()
                    .zip(expected.text.lines())
                    .position(|(a, b)| a != b);
                Some(format!("text from row {row:?}"))
            } else if out.source_first_lines != expected.source_first_lines
                || out.source_lines != expected.source_lines
            {
                Some("row maps".to_owned())
            } else if out.headings.len() != expected.headings.len()
                || out.headings.iter().zip(&expected.headings).any(|(a, b)| {
                    (a.row, a.offset, a.level, &a.title) != (b.row, b.offset, b.level, &b.title)
                })
            {
                Some("heading rows".to_owned())
            } else if out.code_blocks.len() != expected.code_blocks.len()
                || out
                    .code_blocks
                    .iter()
                    .zip(&expected.code_blocks)
                    .any(|(a, b)| {
                        (a.start_row, a.end_row, a.start_byte, a.end_byte, a.indent)
                            != (b.start_row, b.end_row, b.start_byte, b.end_byte, b.indent)
                    })
            {
                Some("code block spans".to_owned())
            } else {
                None
            };
            if let Some(what) = what {
                differences.push(format!(
                    "{path} at {width}, color {color}, plain {plain}: {what}"
                ));
            }
        }
    }
    (differences, refusals)
}

fn repository_org_files() -> Vec<(String, Vec<u8>)> {
    crate::test_fixtures::org_files()
        .map(|(path, bytes)| (path.to_owned(), bytes.to_vec()))
        .collect()
}

/// Every Org file of the repository renders byte-identically through
/// the pass, or is refused and drawn by the reference.
fn assert_repository_parity(width: usize) {
    let files = repository_org_files();
    assert!(files.len() > 100, "{} Org corpus files", files.len());
    let (differences, refusals) = corpus_parity(&files, width);
    assert!(differences.is_empty(), "{differences:#?}");
    // Most of the corpus goes through the pass, so the comparison is
    // not vacuous.
    assert!(refusals.len() * 10 < files.len(), "{refusals:#?}");
}

#[test]
fn repository_org_files_render_as_the_reference_does_at_100_columns() {
    assert_repository_parity(100);
}

#[test]
fn repository_org_files_render_as_the_reference_does_at_54_columns() {
    assert_repository_parity(54);
}

#[test]
fn repository_org_files_render_as_the_reference_does_at_30_columns() {
    assert_repository_parity(30);
}

/// With `hide-emphasis-markers` off the markers stay in the text; the
/// pass and the reference must still agree on the wrapped rows.
#[test]
fn repository_org_files_render_as_the_reference_does_with_markers_shown() {
    let source = "a *bold* and ~code~ and /it/ =verb=\n";
    let none = Folds::new();
    let hidden = render_reference(&input(source, 60, false, &none)).text;
    crate::tui::faces::show_emphasis_markers();
    let shown = render_reference(&input(source, 60, false, &none)).text;
    assert_ne!(shown, hidden, "the setting changes the text");
    assert!(shown.contains("*bold*"), "{shown}");
    let mut out = RenderOutput::default();
    Renderer::default().render(&input(source, 60, false, &none), &mut out);
    assert_eq!(out.fallback, None);
    assert_eq!(out.text, shown);
    for width in [100, 54, 30] {
        assert_repository_parity(width);
    }
}

/// Parity over the Org files below `PERE_PARITY_DIR` at 100, 54 and 30
/// columns, printing the refusals. The synthetic corpus is the output of
/// the C210 spike's generators (`~/.cache/peregrine/c210/receipts/`:
/// `gen_org.py 600`, `gen_org.py 60`, `TABLES=0 gen_org.py 120` and
/// `gen_broken.py DIR 20000`), kept in `~/.cache/peregrine/c216/corpus/`.
#[test]
#[ignore = "corpus harness: PERE_PARITY_DIR=DIR, run with --ignored --nocapture"]
fn corpus_renders_as_the_reference_does() {
    fn collect(directory: &Path, files: &mut Vec<(String, Vec<u8>)>) {
        let mut entries: Vec<_> = std::fs::read_dir(directory)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        entries.sort();
        for path in entries {
            if path.is_dir() {
                collect(&path, files);
            } else if path.extension().is_some_and(|extension| extension == "org") {
                let bytes = std::fs::read(&path).unwrap();
                files.push((path.display().to_string(), bytes));
            }
        }
    }
    let Ok(directory) = std::env::var("PERE_PARITY_DIR") else {
        return;
    };
    let mut files = Vec::new();
    collect(Path::new(&directory), &mut files);
    assert!(!files.is_empty(), "no Org files below {directory}");
    let mut differences = Vec::new();
    for width in [100, 54, 30] {
        let (found, refusals) = corpus_parity(&files, width);
        println!(
            "width {width}: {} files, {} differ, {} refused",
            files.len(),
            found.len(),
            refusals.len()
        );
        for refusal in refusals {
            println!("  refused {refusal}");
        }
        differences.extend(found);
    }
    assert!(differences.is_empty(), "{differences:#?}");
}

#[test]
fn refused_text_falls_back_to_the_reference_and_says_why() {
    let source =
        "* H\n:PROPERTIES:\n:ID: x\n:END:\n- item\n  more\n#+begin_src sh\necho x\n#+end_src\n";
    let none = Folds::new();
    let viewer = input(source, 60, true, &none);
    let print = RenderInput {
        theme: crate::tui::faces::current(),
        highlight_source_blocks: true,
        ..viewer
    };
    let literals = crate::document::Literals::new(vec![crate::document::LiteralSpan {
        start: 4,
        end: 8,
        kind: crate::document::LiteralKind::Text,
    }]);
    let cases = [
        (
            input("a \\alpha b\n", 60, true, &none),
            "entity, latex or line break",
        ),
        (print, "block highlighted in the render"),
        (
            RenderInput {
                theme: crate::tui::faces::current(),
                literals: literals.view(0..source.len()),
                ..viewer
            },
            "literal spans",
        ),
    ];
    for (case, what) in &cases {
        let mut out = RenderOutput::default();
        Renderer::default().render(case, &mut out);
        assert_eq!(out.fallback.map(|refused| refused.what), Some(*what));
        // Only a refusal at a construct has an offset: the rest refuse
        // the whole render and are not news for `*log*`.
        let whole = *what == "literal spans";
        assert_eq!(out.fallback.unwrap().offset.is_none(), whole, "{what}");
        let expected = render_reference(case);
        assert_eq!(out.text, expected.text, "{what}");
        assert_eq!(out.source_lines, expected.source_lines, "{what}");
    }
    // A plain render highlights nothing, so the pass draws it.
    let mut out = RenderOutput::default();
    Renderer::default().render(
        &RenderInput {
            theme: crate::tui::faces::current(),
            color: false,
            ..print
        },
        &mut out,
    );
    assert_eq!(out.fallback, None);
    assert_eq!(
        out.text,
        render_reference(&RenderInput {
            theme: crate::tui::faces::current(),
            color: false,
            ..print
        })
        .text
    );
}

#[test]
fn bounded_prepared_renderer_keeps_visible_styles_links_and_positions() {
    use crate::document::OutlineDocument;
    use crate::mode::{MARKDOWN_MODE, ORG_MODE};

    let paragraph = "A λ paragraph with *bold* and [[file:x][linked words]] ".repeat(80);
    let table = format!("| {} | second |\n|---+---|\n", "wide λ cell ".repeat(100));
    let block = format!(
        "#+begin_example\n{}\n#+end_example\n",
        "block λ content ".repeat(100)
    );
    let refused = format!("Before [[file:x][multi\nline link]] {paragraph}\n");
    let qualified = format!(
        "#+begin_src rust\n{}#+end_src\n{}",
        "fn example() { let n = 1; }\n".repeat(40),
        "tail prose\n".repeat(80)
    );
    let refused_block = format!("[[file:x][multi\nline link]]\n{qualified}");
    let markdown = format!(
        "# Heading\n\n{}\n",
        "Markdown λ with **bold** and [link](target.md) ".repeat(100)
    );
    let fixtures = [
        (
            &ORG_MODE,
            "paragraph.org",
            format!("* Heading\n{paragraph}\n"),
        ),
        (&ORG_MODE, "table.org", format!("* Heading\n{table}")),
        (&ORG_MODE, "block.org", format!("* Heading\n{block}")),
        (&ORG_MODE, "refused.org", refused),
        (&ORG_MODE, "qualified.org", qualified),
        (&ORG_MODE, "refused-block.org", refused_block),
        (&MARKDOWN_MODE, "markdown.md", markdown),
    ];
    for (mode, path, source) in fixtures {
        let document = OutlineDocument::from_source(mode, &source, Path::new(path));
        let folds = Folds::new();
        for width in [100, 54] {
            let request = RenderInput {
                theme: crate::tui::faces::current(),
                source: &document,
                width,
                color: true,
                folded: &folds,
                show_drawers: false,
                highlight_source_blocks: false,
                layout: ParagraphLayout::for_mode(mode),
                literals: document.literals().view(0..document.len()),
                todo: Some(document.todo_keywords()),
                meta: None,
            };
            for limit in [1, 2, 3, 8] {
                let refusal = path
                    .starts_with("refused")
                    .then_some("multiline link description");
                assert_renderer_parity(request, refusal, Some((&document, limit)));
            }
        }
    }
}

#[test]
fn bounded_block_reports_unsupported_syntax_in_its_complete_context() {
    let source = format!(
        "* Heading\n#+begin_example\n{}[[file:x][linked]]\n#+end_example\n",
        "Visible block line.\n".repeat(40),
    );
    let folds = Folds::new();
    let request = input(&source, 54, true, &folds);
    let mut renderer = Renderer::default();
    let mut full = RenderOutput::default();
    renderer.render(&request, &mut full);
    let mut bounded = RenderOutput::default();
    renderer.render_with_budget(&request, &mut bounded, Some(8));
    assert_eq!(
        full.fallback.map(|refused| refused.what),
        Some("link or target in a block")
    );
    assert_eq!(
        bounded.fallback.map(|refused| refused.what),
        full.fallback.map(|refused| refused.what)
    );
}

#[test]
fn warm_bounded_render_and_index_allocate_nothing() {
    let source = format!(
        "* Heading\n{}",
        "Some wrapped body with λ and words.\n\n".repeat(200)
    );
    let folds = Folds::new();
    let request = input(&source, 54, true, &folds);
    let mut renderer = Renderer::default();
    let mut output = RenderOutput::default();
    for _ in 0..4 {
        renderer.render_with_budget(&request, &mut output, Some(12));
        output.index_rows();
    }
    let ((), allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..4 {
            renderer.render_with_budget(&request, &mut output, Some(12));
            output.index_rows();
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn inline_classification_fused_span_visits_scale_linearly() {
    for kind in ["recognized", "recovered", "urls", "dollars"] {
        let mut visits = Vec::new();
        for count in [32, 64] {
            let source = crate::render::tests::inline_classification::scaling_line(kind, count);
            let mut fused = Fused::default();
            fused
                .render(&input(&source, 100, true, &Folds::new()))
                .expect("accepted fused control");
            assert_eq!(
                fused.text,
                render_reference(&input(&source, 100, true, &Folds::new())).text
            );
            visits.push(fused.classification.work.visits);
        }
        assert!(visits[0] > 0, "{kind}: no span work observed");
        assert!(visits[1] <= visits[0] * 2 + 8, "{kind}: {visits:?}");
    }
}

#[test]
fn inline_classification_fused_keeps_recognized_spans_borrowed() {
    let source = crate::render::tests::inline_classification::scaling_line("recognized", 32);
    let mut fused = Fused::default();
    fused
        .render(&input(&source, 100, true, &Folds::new()))
        .unwrap();
    assert_eq!(fused.classification.brackets.capacity(), 0);
    assert_eq!(fused.classification.output.capacity(), 0);
    assert_eq!(fused.classification.merged.capacity(), 0);
}

#[test]
fn inline_classification_fused_parity_and_warm_allocations() {
    let math = "@@html:$x$@@";
    let folds = Folds::new();
    let mut fused = Fused::default();
    let refusal = fused.render(&input(math, 54, true, &folds)).unwrap_err();
    assert_eq!(
        refusal,
        super::Unsupported {
            offset: Some(7),
            what: "dollar math"
        }
    );
    assert_renderer_parity(input(math, 54, true, &folds), Some("dollar math"), None);
    let source = "* Links
*outside [[file:a][one]] and [[file:b][two]] end*
=blocked [[file:c][code]]= https://open.test, *https://bold.test* and =https://blocked.test=.
[[file:$HOME][dollar target]] =$blocked$=
";
    for width in [100, 54] {
        for source in [source, "See https://open.test."] {
            for color in [false, true] {
                assert_full_parity(input(source, width, color, &folds));
            }
            let mut fused = Fused::default();
            let request = input(source, width, true, &folds);
            fused.render(&request).unwrap();
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                for _ in 0..16 {
                    fused.render(&request).unwrap();
                }
            });
            assert_eq!(allocations, 0);
        }
    }
}

#[test]
fn bounded_parent_list_work_does_not_follow_unshown_children() {
    for count in [16, 4096] {
        let source = format!("- parent\n{}", "  - child\n".repeat(count));
        let document = crate::document::OutlineDocument::from_source(
            &crate::mode::ORG_MODE,
            &source,
            Path::new("list.org"),
        );
        let folds = Folds::new();
        let request = input(&source, 54, true, &folds);
        for facts in [None, Some((document.fold_facts(), 0))] {
            let mut renderer = Renderer::default();
            let mut output = RenderOutput::default();
            renderer.render_with_budget_and_headings(&request, &mut output, Some(1), None, facts);
            assert!(
                renderer.fused.paragraph.items.work <= 10,
                "{count} children: {}",
                renderer.fused.paragraph.items.work
            );
            output.index_rows();
            assert!(output.plain_rows().next().unwrap().contains("parent"));
        }
    }
}

#[test]
fn published_item_facts_match_raw_list_render_for_sections_and_folds() {
    let source = "* Heading\n- parent\n  - child\n    child text\n  parent continuation\n- next\n  final text\n";
    let document = crate::document::OutlineDocument::from_source(
        &crate::mode::ORG_MODE,
        source,
        Path::new("list.org"),
    );
    let base = source.find("- parent").unwrap();
    let section = &source[base..];
    for folded in [false, true] {
        let mut folds = Folds::new();
        if folded {
            folds.set(0, Some(Fold::Subtree));
        }
        let request = input(section, 54, true, &folds);
        let mut raw = RenderOutput::default();
        let mut prepared = RenderOutput::default();
        Renderer::default().render(&request, &mut raw);
        Renderer::default().render_with_budget_and_headings(
            &request,
            &mut prepared,
            None,
            None,
            Some((document.fold_facts(), base)),
        );
        assert_eq!(prepared.text, raw.text);
        assert_eq!(prepared.source_lines, raw.source_lines);
    }
}

#[test]
fn raw_list_continuation_work_does_not_scale_with_nesting_depth() {
    for depth in [1, 8, 32] {
        let mut source = String::new();
        for level in 0..depth {
            source.push_str(&format!("{}- item\n", "  ".repeat(level)));
        }
        let continuation_start = source.len();
        source.push_str(&format!("{}words\n", "  ".repeat(depth)).repeat(64));
        let mut context = super::super::ListContext::default();
        let mut walk = super::super::ListWalk::new(&source, None);
        let mut offset = 0;
        let mut before = 0;
        for raw in source.split_inclusive('\n') {
            if offset == continuation_start {
                before = context.work;
            }
            let line = raw.trim_end_matches('\n');
            context.observe(
                &source,
                offset,
                super::super::list_marker(line, false),
                &mut walk,
            );
            if offset == 0 {
                assert_eq!(context.work, 4, "the current marker is already measured");
            }
            offset += raw.len();
        }
        assert!(
            context.work - before <= 256,
            "depth {depth}: {} work units",
            context.work - before
        );
    }
}

#[test]
fn list_free_lines_skip_item_reducer_work() {
    let source = "ordinary prose\n  more prose\n\n".repeat(128);
    let document = crate::document::OutlineDocument::from_source(
        &crate::mode::ORG_MODE,
        &source,
        Path::new("plain.org"),
    );
    for facts in [None, Some((document.fold_facts(), 0))] {
        let mut context = super::super::ListContext::default();
        let mut walk = super::super::ListWalk::new(&source, facts);
        let mut offset = 0;
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for raw in source.split_inclusive('\n') {
                let line = raw.trim_end_matches('\n');
                let marker = super::super::list_marker(line, false);
                context.observe(&source, offset, marker, &mut walk);
                assert!(!context.admits(line, line, true, marker));
                offset += raw.len();
            }
        });
        assert_eq!(context.work, 0);
        assert_eq!(context.admission_trims.get(), 0);
        assert_eq!(allocations, 0);
    }
}
