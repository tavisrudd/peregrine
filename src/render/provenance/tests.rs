fn audit_publication_parity(
    audit: &crate::render::RenderOutput,
    production: &crate::render::RenderOutput,
) {
    assert_eq!(audit.text, production.text);
    assert_eq!(audit.source_lines, production.source_lines);
    assert_eq!(audit.source_first_lines, production.source_first_lines);
    assert_eq!(audit.drawn, production.drawn);
    assert_eq!(
        audit
            .headings
            .iter()
            .map(|heading| (heading.row, heading.offset, heading.level, &heading.title))
            .collect::<Vec<_>>(),
        production
            .headings
            .iter()
            .map(|heading| (heading.row, heading.offset, heading.level, &heading.title))
            .collect::<Vec<_>>()
    );
    assert_eq!(
        audit
            .code_blocks
            .iter()
            .map(|block| (
                block.start_row,
                block.end_row,
                block.start_byte,
                block.end_byte,
                block.indent
            ))
            .collect::<Vec<_>>(),
        production
            .code_blocks
            .iter()
            .map(|block| (
                block.start_row,
                block.end_row,
                block.start_byte,
                block.end_byte,
                block.indent
            ))
            .collect::<Vec<_>>()
    );
    assert_eq!(
        audit
            .provenance
            .iter()
            .filter(|run| run.kind.has_source())
            .cloned()
            .collect::<Vec<_>>(),
        production.provenance
    );
    assert!(
        production
            .provenance
            .iter()
            .all(|run| run.kind.has_source())
    );
}

#[test]
fn classified_composition_preserves_chrome_without_source_authority() {
    use super::*;
    let mut text = String::new();
    let mut sources = Vec::new();
    appearance_if::<true>(&mut text, &mut sources, "\x1b[1m");
    let content = text.len();
    copy_if::<true>(&mut text, &mut sources, "word", 20);
    let chrome = text.len();
    decoration_if::<true>(&mut text, &mut sources, "●");
    let copies = [
        Run {
            kind: Kind::Decoration,
            rendered: 0..2,
            source: 0..0,
        },
        Run {
            kind: Kind::Copied,
            rendered: 2..2 + text.len(),
            source: 0..text.len(),
        },
    ];
    let mut classified = Vec::new();
    compose_classified(&mut classified, &copies, &sources);
    assert_eq!(classified[0].kind, Kind::Decoration);
    assert_eq!(classified[1].kind, Kind::Appearance);
    assert_eq!(classified[2].source, 20..24);
    assert_eq!(classified[2].rendered, 2 + content..2 + content + 4);
    assert_eq!(classified[3].kind, Kind::Decoration);
    let rendered = format!("  {text}");
    let source = format!("{}word", " ".repeat(20));
    assert!(crate::render::conversion::Conversion::validates(
        &rendered,
        &classified,
        &source,
        0
    ));
    for omitted in 0..classified.len() {
        let mut incomplete = classified.clone();
        incomplete.remove(omitted);
        assert!(!crate::render::conversion::Conversion::validates(
            &rendered,
            &incomplete,
            &source,
            0
        ));
    }
    assert!(
        classified
            .iter()
            .filter(|run| !run.kind.has_source())
            .all(|run| run.source.is_empty())
    );
    let mut authority = Vec::new();
    compose(&mut authority, &copies, &sources);
    assert_eq!(authority, vec![classified[2].clone()]);
    let mut clipped = Vec::new();
    compose_window_classified(&mut clipped, &copies, &sources, 2 + content..2 + chrome, 0);
    assert_eq!(
        clipped,
        vec![Run {
            kind: Kind::Copied,
            rendered: 0..4,
            source: 20..24
        }]
    );
    classified.reserve(8);
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..32 {
            classified.clear();
            compose_classified(&mut classified, &copies, &sources);
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn reference_math_tail_and_prepared_markdown_keep_exact_content_proof() {
    use super::Kind;
    use crate::{
        document::OutlineDocument,
        folds::Folds,
        mode::{MARKDOWN_MODE, ORG_MODE},
        render::*,
    };
    for (original, mode, word) in [
        ("$$x\n$$ tailword\nnextword\n", &ORG_MODE, "tailword"),
        ("$$x\n$$ x\n", &ORG_MODE, "x"),
        (
            "$$x\n$$ \u{200b}literal-tail\n",
            &MARKDOWN_MODE,
            "literal-tail",
        ),
        ("x\n", &ORG_MODE, "x"),
        (
            "\\- literal *styled* and later \u{200b} tail\n",
            &MARKDOWN_MODE,
            "literal",
        ),
    ] {
        let document =
            OutlineDocument::from_source(mode, original, std::path::Path::new("fragment.org"));
        let source: &str = &document;
        let folds = Folds::new();
        for color in [false, true] {
            let input = RenderInput {
                theme: crate::tui::faces::current(),
                source,
                width: 54,
                color,
                folded: &folds,
                show_drawers: false,
                highlight_source_blocks: false,
                layout: ParagraphLayout::for_mode(mode),
                literals: document.literals().view(0..source.len()),
                todo: None,
                meta: None,
            };
            let output = super::super::render_reference_with_policy::<true, false>(
                &input,
                Some((document.conversion_facts(), 0)),
            );
            let byte = source.rfind(word).unwrap();
            for at in byte..byte + word.len() {
                let run = output
                    .provenance
                    .iter()
                    .find(|run| run.kind == Kind::Copied && run.source.contains(&at))
                    .unwrap_or_else(|| panic!("missing {word} byte {at}: {:?}", output.text));
                assert_eq!(
                    output.text.as_bytes()[run.rendered.start + at - run.source.start],
                    source.as_bytes()[at]
                );
            }
            if mode == &MARKDOWN_MODE {
                assert_eq!(output.text.matches('\u{200b}').count(), 1);
            }
        }
    }
}

#[test]
fn actual_heading_and_drawer_rows_have_complete_classification() {
    use crate::{document::OutlineDocument, folds::Folds, mode::ORG_MODE, render::*};
    let source = "* TODO [#A] Heading *styled title with many words wrapping across narrow rows*\t tail :tag:\n:PROPERTIES:\n:VALUE: property-value [[file:x][linked-value]]\n:END:\n** COMMENT Comment-title\n* [#λ] Unicode-priority\n";
    let document =
        OutlineDocument::from_source(&ORG_MODE, source, std::path::Path::new("structured.org"));
    for width in [100, 54, 18] {
        for color in [false, true] {
            let mut layout = ParagraphLayout::for_mode(&ORG_MODE);
            layout.decorations = Decorations::Terminal;
            layout.headings.level_numbers = true;
            layout.headings.keyword_markers = KeywordMarkers::Complement;
            let folds = Folds::new();
            let input = RenderInput {
                theme: crate::tui::faces::current(),
                source,
                width,
                color,
                folded: &folds,
                show_drawers: true,
                highlight_source_blocks: false,
                layout,
                literals: document.literals().view(0..source.len()),
                todo: None,
                meta: None,
            };
            let mut renderer = RendererImpl::<true, true>::default();
            renderer.set_conversion_facts(document.conversion_facts(), 0);
            let mut fused = RenderOutput::default();
            renderer.render(&input, &mut fused);
            let reference = super::super::render_reference_with_policy::<true, true>(
                &input,
                Some((document.conversion_facts(), 0)),
            );
            let mut production_renderer = PositionRenderer::default();
            production_renderer.set_conversion_facts(document.conversion_facts(), 0);
            let mut production = RenderOutput::default();
            production_renderer.render(&input, &mut production);
            audit_publication_parity(&fused, &production);
            let production_reference = super::super::render_reference_with_policy::<true, false>(
                &input,
                Some((document.conversion_facts(), 0)),
            );
            audit_publication_parity(&reference, &production_reference);
            for (name, mut output) in [("fused", fused), ("reference", reference)] {
                output.index_rows();
                output.bind_positions(&document, 0);
                let mut start = 0;
                for (row, text) in output.text.split_inclusive('\n').enumerate() {
                    let end = start + text.len();
                    if !output.plain_row(row).trim().is_empty() {
                        assert!(
                            crate::render::conversion::Conversion::validates_window(
                                &output.text,
                                &output.provenance,
                                start..end,
                                source,
                                0,
                            ),
                            "{name}, width={width}, color={color}, row={row}: {text:?}"
                        );
                    }
                    start = end;
                }
                for word in [
                    "TODO",
                    "Heading",
                    "property-value",
                    "linked-value",
                    "Comment-title",
                    "Unicode-priority",
                ] {
                    let start = source.find(word).unwrap();
                    for byte in start..start + word.len() {
                        let point = document
                            .position(byte, crate::document::Affinity::Before)
                            .unwrap();
                        assert!(
                            output.row_for_position(&document, 0, &point).is_some(),
                            "unmapped byte {byte}: {name}, width={width}, color={color}"
                        );
                        let proof = output
                            .provenance
                            .iter()
                            .find(|run| {
                                run.kind == super::Kind::Copied && run.source.contains(&byte)
                            })
                            .unwrap();
                        let rendered = proof.rendered.start + byte - proof.source.start;
                        assert_eq!(output.text.as_bytes()[rendered], source.as_bytes()[byte]);
                    }
                }
            }
        }
    }
}

#[test]
fn actual_table_and_block_rows_require_complete_emission_proof() {
    use crate::{document::OutlineDocument, folds::Folds, mode::ORG_MODE, render::*};
    let source = "* TODO Structured rows\n| left *styled* words [[file:x][visible-label]] with a long continuation | 123 |\n|-----+-----|\n| tablebefore\ttableafter café 界 | |\n#+begin_example\n,* quoted heading\n[[file:x][block-label]]\nwide 界 café\t words long enough to wrap at phone width with a final token\n\n#+end_example\n#+begin_src rust\nlet text = \"café 界\";\n\tlet next = text;\n#+end_src\n";
    let document =
        OutlineDocument::from_source(&ORG_MODE, source, std::path::Path::new("frames.org"));
    for width in [100, 54, 18] {
        for color in [false, true] {
            for plain in [false, true] {
                for folded in [false, true] {
                    let mut folds = Folds::new();
                    if folded {
                        for (at, _) in source.match_indices("#+begin_") {
                            folds.set(at, Some(crate::folds::Fold::Block));
                        }
                    }
                    let mut layout = ParagraphLayout::for_mode(&ORG_MODE);
                    layout.decorations = if plain {
                        Decorations::Plain
                    } else {
                        Decorations::Terminal
                    };
                    let input = RenderInput {
                        theme: crate::tui::faces::current(),
                        source,
                        width,
                        color,
                        folded: &folds,
                        show_drawers: false,
                        highlight_source_blocks: false,
                        layout,
                        literals: document.literals().view(0..source.len()),
                        todo: None,
                        meta: None,
                    };
                    let mut renderer = RendererImpl::<true, true>::default();
                    renderer.set_conversion_facts(document.conversion_facts(), 0);
                    let mut fused = RenderOutput::default();
                    renderer.render(&input, &mut fused);
                    let reference = super::super::render_reference_with_policy::<true, true>(
                        &input,
                        Some((document.conversion_facts(), 0)),
                    );
                    let mut production_renderer = PositionRenderer::default();
                    production_renderer.set_conversion_facts(document.conversion_facts(), 0);
                    let mut production = RenderOutput::default();
                    production_renderer.render(&input, &mut production);
                    audit_publication_parity(&fused, &production);
                    let production_reference =
                        super::super::render_reference_with_policy::<true, false>(
                            &input,
                            Some((document.conversion_facts(), 0)),
                        );
                    audit_publication_parity(&reference, &production_reference);
                    assert_eq!(fused.text, reference.text);
                    for (name, output) in [("fused", fused), ("reference", reference)] {
                        let mut start = 0;
                        for (row, text) in output.text.split_inclusive('\n').enumerate() {
                            let end = start + text.len();
                            if !pere_text::strip_ansi(text).trim().is_empty() {
                                assert!(
                                    crate::render::conversion::Conversion::validates_window(
                                        &output.text,
                                        &output.provenance,
                                        start..end,
                                        source,
                                        0,
                                    ),
                                    "{name}: width {width}, color {color}, plain {plain}, folded {folded}, row {row}: {text:?}"
                                );
                                let addressed: Vec<_> = output
                                    .provenance
                                    .iter()
                                    .filter(|run| {
                                        !run.rendered.is_empty()
                                            && run.rendered.start >= start
                                            && run.rendered.end <= end
                                    })
                                    .cloned()
                                    .collect();
                                for omitted in 0..addressed.len() {
                                    let mut proof = addressed.clone();
                                    proof.remove(omitted);
                                    assert!(
                                        !crate::render::conversion::Conversion::validates_window(
                                            &output.text,
                                            &proof,
                                            start..end,
                                            source,
                                            0,
                                        )
                                    );
                                }
                            }
                            start = end;
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn shared_formatted_writer_rejects_missing_classification_before_wrapping() {
    use super::*;
    use crate::render::{WrapArena, push_formatted};
    let source = "long word";
    for missing in [false, true] {
        let proof = [Run {
            kind: Kind::Copied,
            rendered: 0..source.len(),
            source: 0..source.len(),
        }];
        let mut rows = WrapArena::<true>::with_theme(crate::tui::faces::current());
        let mut output = String::new();
        let mut mapped = Vec::new();
        let mut joined = crate::render::conversion::Joined::default();
        joined.configure(
            Some(std::sync::Arc::new(
                crate::render::conversion::Facts::default(),
            )),
            23,
            crate::render::conversion::Policy {
                theme: 0,
                plain: false,
                color: true,
                markers: false,
            },
        );
        let mut layout = crate::render::conversion::Layout::default();
        let checkpoint = layout.checkpoint();
        push_formatted::<true, true>(
            &mut output,
            &mut rows,
            source,
            5,
            false,
            true,
            "\x1b[1m",
            None,
            crate::render::FormattedPlacement::Left,
            Some((
                source,
                if missing { &[] } else { &proof },
                &mut mapped,
                Some(crate::render::FormattedRecipe {
                    joined: &mut joined,
                    layout: &mut layout,
                    prefix: 0,
                }),
            )),
        );
        if missing {
            let mut replay = Vec::new();
            layout.positions_window(0..output.len(), &mut replay);
            assert!(replay.is_empty());
            assert!(!layout.replay_window(0..output.len(), &mut replay));
            assert!(
                mapped.is_empty(),
                "unclassified source must grant no wrapped authority"
            );
            assert!(!output.is_empty(), "rejection preserves display");
        } else {
            assert!(crate::render::conversion::Conversion::validates(
                &output, &mapped, source, 0
            ));
            for omitted in 0..mapped.len() {
                if mapped[omitted].rendered.is_empty() {
                    continue;
                }
                let mut incomplete = mapped.clone();
                incomplete.remove(omitted);
                assert!(!crate::render::conversion::Conversion::validates(
                    &output,
                    &incomplete,
                    source,
                    0
                ));
            }
            let omitted = mapped
                .iter()
                .position(|run| run.kind == Kind::Decoration && !run.rendered.is_empty())
                .unwrap();
            mapped.remove(omitted);
            let visible = output.clone();
            assert!(!layout.admit_row(
                &output,
                &mut mapped,
                0..output.len(),
                0,
                checkpoint,
                source
            ));
            let mut replay = Vec::new();
            layout.positions_window(0..output.len(), &mut replay);
            assert!(
                replay.is_empty(),
                "rejected formatted proof cannot replay old authority"
            );
            assert_eq!(output, visible);
        }
    }
}

#[test]
fn actual_wrapped_paragraph_separators_keep_consumed_source_endpoints() {
    use crate::{document::OutlineDocument, folds::Folds, mode::ORG_MODE, render::*};
    for width in [54usize, 18] {
        for separator in ["\t", "\u{2003}\u{2003}"] {
            let source = format!(
                "* Heading\n{} alpha{separator}beta\n",
                "p".repeat(width - 4)
            );
            let document = OutlineDocument::from_source(
                &ORG_MODE,
                &source,
                std::path::Path::new("separators.org"),
            );
            let alpha = source.find("alpha").unwrap();
            let beta = source.find("beta").unwrap();
            let mut layout = ParagraphLayout::for_mode(&ORG_MODE);
            layout.decorations = Decorations::Terminal;
            let folds = Folds::new();
            let input = RenderInput {
                theme: crate::tui::faces::current(),
                source: &source,
                width,
                color: false,
                folded: &folds,
                show_drawers: false,
                highlight_source_blocks: false,
                layout,
                literals: document.literals().view(0..source.len()),
                todo: None,
                meta: None,
            };
            let mut renderer = PositionRenderer::default();
            renderer.set_conversion_facts(document.conversion_facts(), 0);
            let mut canonical = RenderOutput::default();
            renderer.render(&input, &mut canonical);
            let direct = super::super::render_reference_impl::<true>(&input);
            assert_eq!(canonical.text, direct.text);
            for mut output in [canonical, direct] {
                output.index_rows();
                output.bind_positions(&document, 0);
                let (row, column) = (0..output.row_count())
                    .find_map(|row| {
                        output
                            .plain_row(row)
                            .find("alpha beta")
                            .map(|column| (row, column))
                    })
                    .unwrap();
                assert!(row > 1, "prefix must force paragraph wrapping");
                let mut runs = Vec::new();
                output.row_position_runs(&document, row, 0, &mut runs);
                assert!(runs.iter().any(|run| run.kind == super::Kind::Replacement
                    && run.rendered == (column + 5..column + 6)
                    && run.source == (alpha + 5..beta)));
                let position = output
                    .position_at_plain_byte(&document, 0, row, column + 5)
                    .unwrap();
                assert_eq!(position.byte(), alpha + 5);
                for (word, source_start, display_start) in
                    [("alpha", alpha, column), ("beta", beta, column + 6)]
                {
                    for offset in 0..word.len() {
                        assert_eq!(
                            output
                                .position_at_plain_byte(&document, 0, row, display_start + offset)
                                .unwrap()
                                .byte(),
                            source_start + offset
                        );
                    }
                }
                for run in output
                    .provenance
                    .iter()
                    .filter(|run| run.kind == super::Kind::Copied)
                {
                    assert_eq!(
                        &output.text[run.rendered.clone()],
                        &source[run.source.clone()]
                    );
                }
            }
        }
    }
}

#[test]
fn transformed_chrome_keeps_classification_without_source_authority() {
    use super::*;
    let sources = [Run {
        kind: Kind::Decoration,
        rendered: 0..1,
        source: 0..0,
    }];
    let layout = [Run {
        kind: Kind::Replacement,
        rendered: 0..4,
        source: 0..1,
    }];
    let mut classified = Vec::new();
    compose_classified(&mut classified, &layout, &sources);
    assert_eq!(
        classified,
        vec![Run {
            kind: Kind::Decoration,
            rendered: 0..4,
            source: 0..0
        }]
    );
    assert!(crate::render::conversion::Conversion::validates(
        "    ",
        &classified,
        "",
        0
    ));
    let mut authority = Vec::new();
    compose(&mut authority, &layout, &sources);
    assert!(authority.is_empty());
    let appearance = [Run {
        kind: Kind::Appearance,
        rendered: 0..4,
        source: 0..0,
    }];
    let transformed = [Run {
        kind: Kind::Replacement,
        rendered: 0..1,
        source: 0..4,
    }];
    classified.clear();
    compose_classified(&mut classified, &transformed, &appearance);
    assert_eq!(classified[0].kind, Kind::Appearance);
    assert!(!crate::render::conversion::Conversion::validates(
        "x",
        &classified,
        "",
        0
    ));
}

#[test]
fn repeated_classified_chrome_uses_one_run_without_temporary_values() {
    use super::*;
    let mut text = String::with_capacity(128);
    let mut runs = Vec::with_capacity(4);
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        decoration_spaces_if::<true>(&mut text, &mut runs, 3);
        decoration_repeat_if::<true>(&mut text, &mut runs, "─", 7);
    });
    assert_eq!(allocations, 0);
    assert_eq!(text, "   ───────");
    assert_eq!(runs.len(), 2);
    assert!(
        runs.iter()
            .all(|run| run.kind == Kind::Decoration && run.source.is_empty())
    );
    decoration_repeat_if::<true>(&mut text, &mut runs, "", 8);
    decoration_spaces_if::<true>(&mut text, &mut runs, 0);
    assert_eq!(runs.len(), 2);
}

#[test]
fn unaddressable_classification_cannot_manufacture_source_zero() {
    use super::{Kind, Run};
    use crate::{document::OutlineDocument, mode::ORG_MODE, render::RenderOutput};
    let document =
        OutlineDocument::from_source(&ORG_MODE, "source", std::path::Path::new("proof.org"));
    for kind in [Kind::Decoration, Kind::Appearance] {
        let mut output = RenderOutput {
            text: "chrome\n".into(),
            ..RenderOutput::default()
        };
        output.provenance.push(Run {
            kind,
            rendered: 0..6,
            source: 0..0,
        });
        output.index_rows();
        output.bind_positions(&document, 0);
        assert!(output.position_at_plain_byte(&document, 0, 0, 0).is_none());
        assert!(output.position_at_plain_byte(&document, 0, 0, 6).is_none());
        assert!(
            output
                .row_boundary_position(&document, 0, 0, false)
                .is_none()
        );
    }
}

#[test]
fn c307_tables_tabs_blocks_and_hidden_syntax_share_correspondence() {
    use crate::{
        document::{Affinity, OutlineDocument},
        folds::Folds,
        mode::ORG_MODE,
        render::*,
    };
    let source = "* Heading\tλ界\nText *hiddenword* suffix.\n| leftone lefttwo leftthree leftfour leftfive leftsix leftseven leftfinal | rightone righttwo rightthree rightfour rightfive rightsix rightseven rightfinal |\n| tablebefore\ttableafter | othercell |\n#+begin_example\n,* commaword λ界\tblockafter and long block content extending to later rows for the copied ending token.\nblockfinal independently addressable.\n[[file:else.org][blocklabel]]\n#+end_example\n";
    let document =
        OutlineDocument::from_source(&ORG_MODE, source, std::path::Path::new("all-producers.org"));
    for width in [100, 54] {
        let input = RenderInput {
            theme: crate::tui::faces::current(),
            source,
            width,
            color: true,
            folded: &Folds::new(),
            show_drawers: false,
            highlight_source_blocks: false,
            layout: ParagraphLayout::for_mode(&ORG_MODE),
            literals: document.literals().view(0..source.len()),
            todo: None,
            meta: None,
        };
        for reference in [false, true] {
            let mut output = if reference {
                render_reference_impl::<true>(&input)
            } else {
                let mut out = RenderOutput::default();
                PositionRenderer::default().render(&input, &mut out);
                out
            };
            output.index_rows();
            output.bind_positions(&document, 0);
            for word in [
                "λ界",
                "hiddenword",
                "leftfinal",
                "rightfinal",
                "tablebefore",
                "tableafter",
                "othercell",
                "commaword",
                "blockafter",
                "blockfinal",
                "blocklabel",
            ] {
                let (row, byte) = (0..output.row_count())
                    .find_map(|row| output.plain_row(row).find(word).map(|byte| (row, byte)))
                    .unwrap_or_else(|| panic!("missing {word}: {}", output.index.plain));
                let at = output
                    .position_at_plain_byte(&document, 0, row, byte)
                    .unwrap_or_else(|| panic!("unmapped {word}, {width}, {reference}"));
                assert_eq!(
                    at.byte(),
                    source.find(word).unwrap(),
                    "{word}, {width}, {reference}"
                );
                assert_eq!(
                    output.row_for_position(&document, 0, &at),
                    Some(row),
                    "reverse {word}, {width}, {reference}"
                );
            }
            let comma = source.find(",*").unwrap();
            let hidden = document.position(comma, Affinity::Before).unwrap();
            assert!(output.row_for_position(&document, 0, &hidden).is_some());
            assert!(
                output
                    .provenance
                    .iter()
                    .any(|run| run.kind == super::Kind::Hidden && run.source == (comma..comma + 1))
            );
            assert!(
                output
                    .provenance
                    .iter()
                    .any(|run| run.kind == super::Kind::Replacement
                        && source[run.source.clone()].contains('\t'))
            );
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                for _ in 0..128 {
                    std::hint::black_box(output.row_for_position(&document, 0, &hidden));
                }
            });
            assert_eq!(allocations, 0);
            let headless = render_reference_impl::<false>(&input);
            assert!(headless.provenance.is_empty());
            assert_eq!(headless.text, output.text);
        }
    }
}

#[test]
fn c307_fused_tables_and_literal_blocks_keep_reordered_source_positions() {
    use crate::{document::OutlineDocument, folds::Folds, mode::ORG_MODE, render::*};
    let source = "* Heading\n| leftone lefttwo leftthree leftfour leftfive leftsix leftseven leftfinal | rightone righttwo rightthree rightfour rightfive rightsix rightseven rightfinal |\n#+begin_example\n  ,* commaword λ界 and long example content across several wrapped output rows.\nblockfinal independently addressable.\n#+end_example\n";
    let document =
        OutlineDocument::from_source(&ORG_MODE, source, std::path::Path::new("fused.org"));
    for width in [100, 54] {
        let folds = Folds::new();
        let input = RenderInput {
            theme: crate::tui::faces::current(),
            source,
            width,
            color: true,
            folded: &folds,
            show_drawers: false,
            highlight_source_blocks: false,
            layout: ParagraphLayout::for_mode(&ORG_MODE),
            literals: document.literals().view(0..source.len()),
            todo: None,
            meta: None,
        };
        let mut renderer = fused::FusedImpl::<true>::default();
        renderer
            .render(&input)
            .expect("fixture exercises the fused writer");
        let mut output = RenderOutput::default();
        PositionRenderer::default().render(&input, &mut output);
        assert!(output.fallback.is_none());
        output.index_rows();
        output.bind_positions(&document, 0);
        assert!(
            !output.index.source_order.is_empty(),
            "wrapped table reorders cell source spans"
        );
        for word in ["leftfinal", "rightfinal", "commaword", "λ界", "blockfinal"] {
            let (row, byte) = (0..output.row_count())
                .find_map(|row| output.plain_row(row).find(word).map(|byte| (row, byte)))
                .unwrap();
            let position = output
                .position_at_plain_byte(&document, 0, row, byte)
                .unwrap();
            assert_eq!(position.byte(), source.find(word).unwrap());
            assert_eq!(output.row_for_position(&document, 0, &position), Some(row));
        }
        let headless = render_reference_impl::<false>(&input);
        assert_eq!(headless.text, output.text);
        let first = source.find("leftfinal").unwrap();
        let position = document
            .position(first, crate::document::Affinity::Before)
            .unwrap();
        let row = output.row_for_position(&document, 0, &position).unwrap();
        // Inserting a row rebuilds row/source indices, rather than reusing
        // indices that describe the previous emitted image. The row is
        // blank, which the readable-glyph guard passes.
        output.text.insert(0, '\n');
        for run in &mut output.provenance {
            run.rendered.start += 1;
            run.rendered.end += 1;
        }
        output.source_first_lines.insert(0, None);
        output.source_lines.insert(0, None);
        output.index_rows();
        assert_eq!(
            output.row_for_position(&document, 0, &position),
            Some(row + 1)
        );
        let canonical_source = format!("preamble\n{source}");
        let canonical = OutlineDocument::from_source(
            &ORG_MODE,
            &canonical_source,
            std::path::Path::new("canonical.org"),
        );
        let base = "preamble\n".len();
        output.bind_positions(&canonical, base);
        assert!(output.row_for_position(&document, 0, &position).is_none());
        let position = canonical
            .position(base + first, crate::document::Affinity::Before)
            .unwrap();
        assert_eq!(
            output.row_for_position(&canonical, base, &position),
            Some(row + 1)
        );
        assert!(output.row_for_position(&canonical, 0, &position).is_none());
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..128 {
                std::hint::black_box(output.row_for_position(&canonical, base, &position));
            }
        });
        assert_eq!(allocations, 0);
    }
}

#[test]
fn c307_replacement_composes_only_syntax_boundaries() {
    use super::*;
    let source = Run {
        kind: Kind::Replacement,
        rendered: 0..6,
        source: 12..20,
    };
    let copy = Run {
        kind: Kind::Copied,
        rendered: 4..7,
        source: 2..5,
    };
    let mut output = Vec::new();
    compose(&mut output, &[copy], &[source]);
    assert_eq!(
        output,
        vec![Run {
            kind: Kind::Replacement,
            rendered: 4..7,
            source: 12..20
        }]
    );
    let run = &output[0];
    assert_eq!(run.boundary(5, false), 12);
    assert_eq!(run.boundary(5, true), 20);
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..1024 {
            std::hint::black_box(run.boundary(5, false));
            std::hint::black_box(run.boundary(6, true));
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn c307_multiline_labels_and_replacements_share_the_selected_renderer_map() {
    use crate::{document::OutlineDocument, folds::Folds, mode::ORG_MODE, render::*};
    let source = "* Heading\n:PROPERTIES:\n:CUSTOM_ID: target\n:END:\nBefore [[file:else.org][first λ界\n  second *bold* label]] after \\alpha x^{12} [[#target]].\n";
    let document =
        OutlineDocument::from_source(&ORG_MODE, source, std::path::Path::new("mapped.org"));
    for width in [100, 54, 18] {
        let input = RenderInput {
            theme: crate::tui::faces::current(),
            source,
            width,
            color: true,
            folded: &Folds::new(),
            show_drawers: false,
            highlight_source_blocks: false,
            layout: ParagraphLayout::for_mode(&ORG_MODE),
            literals: document.literals().view(0..source.len()),
            todo: None,
            meta: None,
        };
        for reference in [false, true] {
            let mut output = if reference {
                render_reference_impl::<true>(&input)
            } else {
                let mut output = RenderOutput::default();
                PositionRenderer::default().render(&input, &mut output);
                output
            };
            output.index_rows();
            output.bind_positions(&document, 0);
            for word in ["Before", "first", "λ界", "second", "bold", "label", "after"] {
                let (row, byte) = (0..output.row_count())
                    .find_map(|row| output.plain_row(row).find(word).map(|byte| (row, byte)))
                    .unwrap();
                let position = output
                    .position_at_plain_byte(&document, 0, row, byte)
                    .unwrap_or_else(|| panic!("{word}, {width}, {reference}"));
                assert_eq!(
                    position.byte(),
                    source.find(word).unwrap(),
                    "{word}, {width}, {reference}"
                );
            }
            for (shown, syntax) in [("α", "\\alpha"), ("¹²", "^{12}")] {
                let (row, byte) = (0..output.row_count())
                    .find_map(|row| output.plain_row(row).find(shown).map(|byte| (row, byte)))
                    .unwrap();
                assert_eq!(
                    output
                        .position_at_plain_byte(&document, 0, row, byte)
                        .unwrap()
                        .byte(),
                    source.find(syntax).unwrap()
                );
                assert!(
                    output
                        .provenance
                        .iter()
                        .any(|run| run.kind == super::Kind::Replacement
                            && run.source.start == source.find(syntax).unwrap())
                );
            }
            let before = document
                .position(
                    source.find("^{12}").unwrap(),
                    crate::document::Affinity::Before,
                )
                .unwrap();
            assert!(output.row_for_position(&document, 0, &before).is_some());
            let interior = document
                .position(before.byte() + 2, crate::document::Affinity::Before)
                .unwrap();
            assert!(
                output.row_for_position(&document, 0, &interior).is_none(),
                "no fabricated replacement interior"
            );
            let mut headless = RenderOutput::default();
            Renderer::default().render(&input, &mut headless);
            assert!(headless.provenance.is_empty());
            assert_eq!(output.text, headless.text);
        }
    }
}

#[test]
fn c307_expanded_label_endpoints_choose_first_and_last_wrapped_fragments() {
    use crate::{
        document::{Affinity, OutlineDocument},
        folds::Folds,
        mode::ORG_MODE,
        render::*,
    };
    let source = "* Long descriptive heading whose inferred label wraps across several visible rows\n:PROPERTIES:\n:CUSTOM_ID: x\n:END:\n[[#x]]\n";
    let document =
        OutlineDocument::from_source(&ORG_MODE, source, std::path::Path::new("inferred.org"));
    let input = RenderInput {
        theme: crate::tui::faces::current(),
        source,
        width: 18,
        color: true,
        folded: &Folds::new(),
        show_drawers: false,
        highlight_source_blocks: false,
        layout: ParagraphLayout::for_mode(&ORG_MODE),
        literals: document.literals().view(0..source.len()),
        todo: None,
        meta: None,
    };
    let mut output = RenderOutput::default();
    PositionRenderer::default().render(&input, &mut output);
    output.index_rows();
    output.bind_positions(&document, 0);
    let start = source.rfind("#x").unwrap();
    let before = document.position(start, Affinity::Before).unwrap();
    let after = document.position(start + 2, Affinity::After).unwrap();
    let first = output.row_for_position(&document, 0, &before).unwrap();
    let last = output.row_for_position(&document, 0, &after).unwrap();
    assert!(last > first, "expanded replacement must cross rows");
    assert!(
        output
            .provenance
            .iter()
            .filter(|run| run.kind == super::Kind::Replacement && run.source == (start..start + 2))
            .count()
            > 1
    );
    let mut rows = Vec::new();
    output.row_position_runs(&document, first, 0, &mut rows);
    let run = rows
        .iter()
        .find(|run| run.kind == super::Kind::Replacement)
        .unwrap();
    assert_eq!(run.boundary(run.rendered.start, false), start);
    output.row_position_runs(&document, last, 0, &mut rows);
    let run = rows
        .iter()
        .find(|run| run.kind == super::Kind::Replacement)
        .unwrap();
    assert_eq!(run.boundary(run.rendered.end, true), start + 2);
}

#[test]
fn c307_wrapped_heading_composition_visits_only_its_row() {
    let text = "word ".repeat(4096);
    let mut rows = super::super::WrapArena::<true>::with_theme(crate::tui::faces::current());
    rows.wrap(&text, 18, false, crate::render::Hang::Marker, false);
    let &(from, to) = rows.ranges.last().unwrap();
    let source = super::Run {
        kind: crate::render::provenance::Kind::Copied,
        rendered: 0..text.len(),
        source: 0..text.len(),
    };
    let mut mapped = Vec::new();
    let mut visited = 0;
    super::compose_window_visit(
        &mut mapped,
        &rows.provenance,
        &[source],
        from..to,
        0,
        || visited += 1,
    );
    assert!(rows.provenance.len() > 1024);
    assert!(
        visited <= 4,
        "one wrapped row visited {visited} source copies"
    );
    assert!(!mapped.is_empty());
    for run in &mapped {
        assert_eq!(
            &rows.text[from + run.rendered.start..from + run.rendered.end],
            &text[run.source.clone()]
        );
    }
}

#[test]
fn block_frame_labels_prove_visible_source_bytes() {
    use crate::{document::OutlineDocument, folds::Folds, mode::ORG_MODE, render::*};
    for opener in ["#+begin_example", "#+begin_src rust"] {
        let source = format!(
            "* Heading\n{opener}\ncontent\n#+end_{}\n",
            if opener.contains("src") {
                "src"
            } else {
                "example"
            }
        );
        let document =
            OutlineDocument::from_source(&ORG_MODE, &source, std::path::Path::new("blocks.org"));
        let begin = source.find("#+").unwrap();
        let word = if opener.contains("src") {
            "rust"
        } else {
            "example"
        };
        let byte = begin
            + if word == "rust" {
                opener.find(word).unwrap()
            } else {
                8
            };
        for folded in [false, true] {
            let mut folds = Folds::new();
            if folded {
                folds.set(begin, Some(crate::folds::Fold::Block));
            }
            let mut layout = ParagraphLayout::for_mode(&ORG_MODE);
            layout.decorations = Decorations::Terminal;
            let input = RenderInput {
                theme: crate::tui::faces::current(),
                source: &source,
                width: 54,
                color: true,
                folded: &folds,
                show_drawers: false,
                highlight_source_blocks: false,
                layout,
                literals: document.literals().view(0..source.len()),
                todo: None,
                meta: None,
            };
            let mut renderer = PositionRenderer::default();
            renderer.set_conversion_facts(document.conversion_facts(), 0);
            let mut fused = RenderOutput::default();
            renderer.render(&input, &mut fused);
            let reference = super::super::render_reference_with_conversions::<true>(
                &input,
                Some((document.conversion_facts(), 0)),
            );
            for mut output in [fused, reference] {
                output.index_rows();
                output.bind_positions(&document, 0);
                let (row, column) = (0..output.row_count())
                    .find_map(|row| output.plain_row(row).find(word).map(|column| (row, column)))
                    .unwrap_or_else(|| panic!("{opener}, folded={folded}: {:?}", output.text));
                for offset in 0..word.len() {
                    assert_eq!(
                        output
                            .position_at_plain_byte(&document, 0, row, column + offset)
                            .unwrap()
                            .byte(),
                        byte + offset
                    );
                }
            }
        }
    }
}

#[test]
fn c307_labels_markers_and_heading_titles_keep_written_source_bytes() {
    use crate::{document::OutlineDocument, folds::Folds, mode::ORG_MODE, render::*};
    let source = "* TODO Heading *boldtitle* [[file:else.org][λ界 label]]\nBody *boldword* and [[file:else.org][described text]] finish.\n";
    let document =
        OutlineDocument::from_source(&ORG_MODE, source, std::path::Path::new("labels.org"));
    for (width, decorations) in [100, 54, 18].into_iter().flat_map(|width| {
        [Decorations::Terminal, Decorations::Plain].map(|decorations| (width, decorations))
    }) {
        let input = RenderInput {
            theme: crate::tui::faces::current(),
            source,
            width,
            color: true,
            folded: &Folds::new(),
            show_drawers: false,
            highlight_source_blocks: false,
            layout: ParagraphLayout::for_mode(&ORG_MODE).with_decorations(decorations),
            literals: document.literals().view(0..source.len()),
            todo: None,
            meta: None,
        };
        for reference in [false, true] {
            let mut output = if reference {
                render_reference_impl::<true>(&input)
            } else {
                let mut output = RenderOutput::default();
                PositionRenderer::default().render(&input, &mut output);
                output
            };
            output.index_rows();
            output.bind_positions(&document, 0);
            for word in [
                "Heading",
                "boldtitle",
                "λ界",
                "label",
                "boldword",
                "described",
                "text",
            ] {
                let (row, byte) = (0..output.row_count())
                    .find_map(|row| output.plain_row(row).find(word).map(|byte| (row, byte)))
                    .unwrap_or_else(|| {
                        panic!("missing {word}, width {width}, reference {reference}")
                    });
                let position = output
                    .position_at_plain_byte(&document, 0, row, byte)
                    .unwrap_or_else(|| {
                        panic!("unmapped {word}, width {width}, reference {reference}")
                    });
                assert_eq!(
                    position.byte(),
                    source.find(word).unwrap(),
                    "{word}, width {width}, reference {reference}"
                );
            }
            assert_eq!(
                output
                    .position_at_plain_byte(&document, 0, 0, 0)
                    .unwrap()
                    .byte(),
                0,
                "displayed heading marker represents its source star"
            );
            if decorations.is_plain() {
                let (row, byte) = (0..output.row_count())
                    .find_map(|row| {
                        output
                            .plain_row(row)
                            .find("*boldword*")
                            .map(|byte| (row, byte))
                    })
                    .unwrap();
                assert_eq!(
                    output
                        .position_at_plain_byte(&document, 0, row, byte)
                        .unwrap()
                        .byte(),
                    source.find("*boldword*").unwrap()
                );
            }
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                for row in 0..output.row_count() {
                    let _ = output.position_at_plain_byte(&document, 0, row, 0);
                }
            });
            assert_eq!(allocations, 0);
            let mut unmapped = RenderOutput::default();
            Renderer::default().render(&input, &mut unmapped);
            assert_eq!(output.text, unmapped.text);
        }
    }
}

#[test]
fn c307_hidden_link_syntax_and_line_end_keep_display_boundaries() {
    use crate::{
        document::{Affinity, OutlineDocument},
        folds::Folds,
        mode::ORG_MODE,
        render::*,
    };
    for source in [
        "Lead [[target][λ label]] suffix.\n",
        "[[target][λ label]]\n",
        "[[target]]\n",
    ] {
        let document =
            OutlineDocument::from_source(&ORG_MODE, source, std::path::Path::new("link-point.org"));
        let folds = Folds::new();
        for color in [false, true] {
            for reference in [false, true] {
                let input = RenderInput {
                    theme: crate::tui::faces::current(),
                    source,
                    width: 100,
                    color,
                    folded: &folds,
                    show_drawers: false,
                    highlight_source_blocks: false,
                    layout: ParagraphLayout::for_mode(&ORG_MODE),
                    literals: document.literals().view(0..source.len()),
                    todo: None,
                    meta: None,
                };
                let mut output = if reference {
                    render_reference_impl::<true>(&input)
                } else {
                    let mut output = RenderOutput::default();
                    PositionRenderer::default().render(&input, &mut output);
                    output
                };
                output.index_rows();
                output.bind_positions(&document, 0);
                let start = source.find("[[").unwrap();
                let end = source.find("]]").unwrap() + 2;
                for byte in (start..=end).filter(|byte| source.is_char_boundary(*byte)) {
                    let position = document.position(byte, Affinity::Before).unwrap();
                    assert_eq!(
                        output.row_for_position(&document, 0, &position),
                        Some(0),
                        "byte {byte}, color {color}, reference {reference}, {source:?}"
                    );
                    if byte < start + 2
                        || source[byte..].starts_with(']')
                        || (source.contains("][") && byte < source.find("][").unwrap() + 2)
                    {
                        assert!(
                            output
                                .display_boundary_for_position(&document, 0, &position)
                                .is_some(),
                            "hidden byte {byte}, color {color}, reference {reference}"
                        );
                    }
                }
                let eol = document
                    .position(source.len() - 1, Affinity::Before)
                    .unwrap();
                assert_eq!(output.row_for_position(&document, 0, &eol), Some(0));
            }
        }
    }
}

#[test]
fn c307_preserved_blank_rows_have_explicit_source_boundaries() {
    use crate::{
        document::{Affinity, OutlineDocument},
        folds::Folds,
        mode::ORG_MODE,
        render::*,
    };
    let source = "First.\n\nSecond.\n";
    let document =
        OutlineDocument::from_source(&ORG_MODE, source, std::path::Path::new("blank.org"));
    let folds = Folds::new();
    for color in [false, true] {
        for reference in [false, true] {
            let input = RenderInput {
                theme: crate::tui::faces::current(),
                source,
                width: 100,
                color,
                folded: &folds,
                show_drawers: false,
                highlight_source_blocks: false,
                layout: ParagraphLayout::for_mode(&ORG_MODE),
                literals: document.literals().view(0..source.len()),
                todo: None,
                meta: None,
            };
            let mut output = if reference {
                render_reference_impl::<true>(&input)
            } else {
                let mut output = RenderOutput::default();
                PositionRenderer::default().render(&input, &mut output);
                output
            };
            output.index_rows();
            output.bind_positions(&document, 0);
            for (byte, row) in [(6, 0), (7, 1), (8, 2)] {
                for affinity in [Affinity::Before, Affinity::After] {
                    let position = document.position(byte, affinity).unwrap();
                    assert_eq!(
                        output.row_for_position(&document, 0, &position),
                        Some(row),
                        "byte {byte}, {affinity:?}, color {color}, reference {reference}"
                    );
                }
            }
            assert_eq!(output.plain_row(1), "");
            let mut runs = Vec::new();
            output.row_position_runs(&document, 1, 0, &mut runs);
            assert_eq!(runs.len(), 1);
            assert_eq!(runs[0].kind, super::Kind::Copied);
            assert_eq!(runs[0].rendered, 0..0);
            assert_eq!(runs[0].source, 7..7);
            assert_eq!(
                output
                    .row_boundary_position(&document, 0, 1, false)
                    .unwrap()
                    .byte(),
                7
            );
            let ((), allocations) = crate::alloc_count::count_allocations(|| {
                for _ in 0..100 {
                    output.row_position_runs(&document, 1, 0, &mut runs);
                }
            });
            assert_eq!(allocations, 0);
        }
    }
}

#[test]
fn c307_heading_prefix_and_tags_keep_requested_source_positions() {
    use crate::{
        document::{Affinity, OutlineDocument},
        folds::Folds,
        mode::ORG_MODE,
        render::*,
    };
    for source in [
        "* H\nBody\n",
        "Body\n* TODO [#A] λ heading :tag:other:\n",
        "* TODO\n",
    ] {
        let document =
            OutlineDocument::from_source(&ORG_MODE, source, std::path::Path::new("heading.org"));
        let folds = Folds::new();
        for color in [false, true] {
            for reference in [false, true] {
                let input = RenderInput {
                    theme: crate::tui::faces::current(),
                    source,
                    width: 54,
                    color,
                    folded: &folds,
                    show_drawers: false,
                    highlight_source_blocks: false,
                    layout: ParagraphLayout::for_mode(&ORG_MODE),
                    literals: document.literals().view(0..source.len()),
                    todo: None,
                    meta: None,
                };
                let mut output = if reference {
                    render_reference_impl::<true>(&input)
                } else {
                    let mut output = RenderOutput::default();
                    PositionRenderer::default().render(&input, &mut output);
                    output
                };
                output.index_rows();
                output.bind_positions(&document, 0);
                let start = source.find('*').unwrap();
                let end = start + source[start..].find('\n').unwrap();
                let row = output.headings[0].row;
                for byte in (start..=end).filter(|byte| source.is_char_boundary(*byte)) {
                    for affinity in [Affinity::Before, Affinity::After] {
                        let position = document.position(byte, affinity).unwrap();
                        assert_eq!(
                            output.row_for_position(&document, 0, &position),
                            Some(row),
                            "byte {byte}, {affinity:?}, color {color}, reference {reference}, {source:?}"
                        );
                        assert_eq!(position.byte(), byte);
                    }
                }
                let prefix = document.position(start, Affinity::Before).unwrap();
                assert!(
                    output
                        .display_boundary_for_position(&document, 0, &prefix)
                        .is_some()
                );
                if let Some(tag) = source.find(":tag:") {
                    let column = output.plain_row(row).find(":tag:").unwrap();
                    assert_eq!(
                        output
                            .position_at_plain_byte(&document, 0, row, column)
                            .unwrap()
                            .byte(),
                        tag
                    );
                }
            }
        }
    }
}

#[test]
fn explicit_display_boundaries_use_indexed_style_spans() {
    use crate::{
        document::{Affinity, OutlineDocument},
        folds::Folds,
        mode::ORG_MODE,
        render::*,
    };
    let source = "Lead *marked* and \\alpha end.\n";
    let document =
        OutlineDocument::from_source(&ORG_MODE, source, std::path::Path::new("display.org"));
    let folds = Folds::new();
    let input = RenderInput {
        theme: crate::tui::faces::current(),
        source,
        width: 100,
        color: true,
        folded: &folds,
        show_drawers: false,
        highlight_source_blocks: false,
        layout: ParagraphLayout::for_mode(&ORG_MODE),
        literals: document.literals().view(0..source.len()),
        todo: None,
        meta: None,
    };
    for reference in [false, true] {
        let mut output = if reference {
            render_reference_impl::<true>(&input)
        } else {
            let mut output = RenderOutput::default();
            PositionRenderer::default().render(&input, &mut output);
            output
        };
        output.index_rows();
        output.bind_positions(&document, 0);
        // Text before the first heading starts at column zero.
        // The hidden opener displays at the first painted source glyph.
        assert!(output.plain_row(0).starts_with("Lead marked"));
        let marker = document
            .position(source.find('*').unwrap(), Affinity::Before)
            .unwrap();
        assert_eq!(
            output.display_boundary_for_position(&document, 0, &marker),
            Some((0, 5))
        );
        assert_eq!(
            output
                .position_at_plain_byte(&document, 0, 0, 5)
                .unwrap()
                .byte(),
            marker.byte() + 1
        );
        let converted = document
            .position(source.find("\\alpha").unwrap(), Affinity::Before)
            .unwrap();
        let byte = output.plain_row(0).find('α').unwrap();
        assert_eq!(
            output.display_boundary_for_position(&document, 0, &converted),
            Some((0, byte))
        );
        let copied = document.position(1, Affinity::Before).unwrap();
        assert!(
            output
                .display_boundary_for_position(&document, 0, &copied)
                .is_none()
        );
        let ((), allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                assert_eq!(
                    output.display_boundary_for_position(&document, 0, &marker),
                    Some((0, 5))
                );
            }
        });
        assert_eq!(allocations, 0);
    }
}

#[test]
fn c307_coalesced_run_is_contained_in_its_addressed_row() {
    use crate::document::{Affinity, OutlineDocument};
    let document = OutlineDocument::from_source(
        &crate::mode::ORG_MODE,
        "a\nb\n",
        std::path::Path::new("rows.org"),
    );
    let mut output = super::super::RenderOutput {
        text: "a\nb\n".to_owned(),
        provenance: vec![super::Run {
            kind: crate::render::provenance::Kind::Copied,
            rendered: 0..4,
            source: 0..4,
        }],
        ..Default::default()
    };
    output.index_rows();
    output.bind_positions(&document, 0);
    let second = document.position(2, Affinity::Before).unwrap();
    assert!(!output.contains_position(&document, 0, 0, &second));
    assert!(output.contains_position(&document, 0, 1, &second));
    let first_end = document.position(1, Affinity::After).unwrap();
    assert!(output.contains_position(&document, 0, 0, &first_end));
    let second_end = document.position(3, Affinity::After).unwrap();
    assert!(!output.contains_position(&document, 0, 0, &second_end));
    assert!(output.contains_position(&document, 0, 1, &second_end));
}

#[test]
fn c307_actual_renderers_keep_repeated_joined_words_and_unicode_bytes() {
    use crate::{
        document::{Affinity, OutlineDocument},
        folds::Folds,
        mode::ORG_MODE,
        render::*,
    };
    let source = "* Heading\nrepeat first line\nrepeat λ界 selected text\nrepeat final line\n";
    let document =
        OutlineDocument::from_source(&ORG_MODE, source, std::path::Path::new("joined.org"));
    for width in [100, 54, 20] {
        let input = RenderInput {
            theme: crate::tui::faces::current(),
            source,
            width,
            color: true,
            folded: &Folds::new(),
            show_drawers: false,
            highlight_source_blocks: false,
            layout: ParagraphLayout::for_mode(&ORG_MODE),
            literals: document.literals().view(0..source.len()),
            todo: None,
            meta: None,
        };
        for reference in [false, true] {
            let mut output = if reference {
                render_reference_impl::<true>(&input)
            } else {
                {
                    let mut output = RenderOutput::default();
                    PositionRenderer::default().render(&input, &mut output);
                    output
                }
            };
            output.index_rows();
            output.bind_positions(&document, 0);
            let row = (0..output.row_count())
                .find(|row| output.plain_row(*row).contains("selected"))
                .unwrap();
            let byte = output.plain_row(row).find("selected").unwrap();
            let position = output
                .position_at_plain_byte(&document, 0, row, byte)
                .unwrap();
            assert_eq!(
                position.byte(),
                source.find("selected").unwrap(),
                "width {width}, reference {reference}"
            );
            assert_eq!(
                document.resolve_position(&position).unwrap().line_column(),
                (3, 11)
            );
            let other =
                OutlineDocument::from_source(&ORG_MODE, source, std::path::Path::new("joined.org"));
            assert!(
                output
                    .position_at_plain_byte(&other, 0, row, byte)
                    .is_none()
            );
            assert!(
                output
                    .position_at_plain_byte(&document, 1, row, byte)
                    .is_none()
            );
            assert_eq!(
                document
                    .position(position.byte(), Affinity::Before)
                    .unwrap(),
                position
            );
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                for _ in 0..100 {
                    std::hint::black_box(output.position_at_plain_byte(&document, 0, row, byte));
                }
            });
            assert_eq!(allocations, 0);
        }
    }
}
#[test]
fn c307_literal_runs_and_retained_map_growth_are_bounded() {
    use crate::{
        document::{Affinity, LiteralKind, LiteralSpan, Literals, OutlineDocument, Projection},
        folds::Folds,
        mode::ORG_MODE,
        render::*,
    };
    let source = "* Heading\nliteral **typed** code and λ界 remain unchanged\n";
    let start = source.find("literal").unwrap();
    let document = OutlineDocument::from_projection(
        &ORG_MODE,
        Projection {
            appearance: Vec::new(),
            actions: Default::default(),
            text: std::borrow::Cow::Borrowed(source),
            origins: None,
            literals: Literals::new(vec![LiteralSpan {
                start,
                end: source.len() - 1,
                kind: LiteralKind::Text,
            }]),
        },
    )
    .unwrap();
    let mut output = RenderOutput::default();
    let input = RenderInput {
        theme: crate::tui::faces::current(),
        source,
        width: 54,
        color: true,
        folded: &Folds::new(),
        show_drawers: false,
        highlight_source_blocks: false,
        layout: ParagraphLayout::for_mode(&ORG_MODE),
        literals: document.literals().view(0..source.len()),
        todo: None,
        meta: None,
    };
    PositionRenderer::default().render(&input, &mut output);
    output.index_rows();
    output.bind_positions(&document, 0);
    let row = (0..output.row_count())
        .find(|row| output.plain_row(*row).contains("typed"))
        .unwrap();
    let byte = output.plain_row(row).find("typed").unwrap();
    assert_eq!(
        output
            .position_at_plain_byte(&document, 0, row, byte)
            .unwrap()
            .byte(),
        source.find("typed").unwrap()
    );
    let large = format!(
        "* Heading\n{}",
        "several ordinary words with repeated spaces in this physical line\n".repeat(1024)
    );
    let document =
        OutlineDocument::from_source(&ORG_MODE, &large, std::path::Path::new("large.org"));
    let input = RenderInput {
        theme: crate::tui::faces::current(),
        source: &large,
        width: 54,
        color: true,
        folded: &Folds::new(),
        show_drawers: false,
        highlight_source_blocks: false,
        layout: ParagraphLayout::for_mode(&ORG_MODE),
        literals: document.literals().view(0..large.len()),
        todo: None,
        meta: None,
    };
    let mut renderer = PositionRenderer::default();
    for _ in 0..3 {
        renderer.render(&input, &mut output);
        output.index_rows();
    }
    // Heading stars now retain their own constant-size visible proof.
    // The repeated body still obeys the same per-source-line/row bound.
    let body_start = large.find('\n').unwrap() + 1;
    let body_runs = output
        .provenance
        .iter()
        .filter(|run| run.source.start >= body_start)
        .count();
    let physical_lines = large.lines().count() - 1;
    let joins = output
        .provenance
        .iter()
        .filter(|run| {
            run.kind == super::Kind::Replacement
                && run.source.start >= body_start
                && large[run.source.clone()].chars().all(char::is_whitespace)
        })
        .count();
    assert!(joins < physical_lines);
    // Source-bearing paragraph separators add one run per represented
    // physical join. Keep the original copied-run bound independently.
    assert!(body_runs - joins < physical_lines + output.row_count());
    let join_storage = joins * std::mem::size_of::<super::Run>();
    assert!(
        output.provenance.len() * std::mem::size_of::<super::Run>()
            <= 2 * large.len() + join_storage
    );
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..5 {
            renderer.render(&input, &mut output);
            output.index_rows();
        }
    });
    assert_eq!(allocations, 0);
    let mut unmapped = RenderOutput::default();
    Renderer::default().render(&input, &mut unmapped);
    assert!(
        unmapped.provenance.is_empty(),
        "headless render does not retain the window map"
    );
    assert_eq!(output.text, unmapped.text);
    let reference = render_reference_impl::<false>(&input);
    assert!(reference.provenance.is_empty());
    assert_eq!(reference.text, unmapped.text);
    output.bind_positions(&document, 0);
    let point = document
        .position(large.find("several").unwrap(), Affinity::Before)
        .unwrap();
    assert!(output.row_for_position(&document, 0, &point).is_some());
    renderer.render(&input, &mut output);
    output.index_rows();
    assert!(
        output.row_for_position(&document, 0, &point).is_none(),
        "reused output needs a new binding"
    );
}

/// Window rows of `document` as a document view lays them out: mapped,
/// bound to the document's positions, then indexed (which runs the
/// readable-glyph guard). Each renderer form the window can reach.
fn readable_glyph_window_rows(
    document: &crate::document::OutlineDocument,
    mode: &'static crate::mode::MajorMode,
    width: usize,
    folds: &crate::folds::Folds,
    show_drawers: bool,
    markers: crate::render::KeywordMarkers,
) -> Vec<(&'static str, crate::render::RenderOutput)> {
    use crate::render::*;
    let source: &str = document;
    let mut layout = ParagraphLayout::for_mode(mode);
    layout.decorations = Decorations::Terminal;
    layout.headings.level_numbers = true;
    layout.headings.keyword_markers = markers;
    let input = RenderInput {
        theme: crate::tui::faces::current(),
        source,
        width,
        color: true,
        folded: folds,
        show_drawers,
        highlight_source_blocks: false,
        layout,
        literals: document.literals().view(0..source.len()),
        todo: Some(document.todo_keywords()),
        meta: MetaRows::of(document),
    };
    let mut production = RenderOutput::default();
    let mut renderer = PositionRenderer::default();
    renderer.set_conversion_facts(document.conversion_facts(), 0);
    renderer.render(&input, &mut production);
    let mut classified = RenderOutput::default();
    let mut renderer = RendererImpl::<true, true>::default();
    renderer.set_conversion_facts(document.conversion_facts(), 0);
    renderer.render(&input, &mut classified);
    let reference = super::super::render_reference_with_policy::<true, true>(
        &input,
        Some((document.conversion_facts(), 0)),
    );
    let mut outputs = vec![
        ("production", production),
        ("classified", classified),
        ("reference", reference),
    ];
    for (_, output) in &mut outputs {
        output.bind_positions(document, 0);
        output.index_rows();
    }
    outputs
}

#[test]
fn readable_glyph_guard_holds_on_card_titled_table_block_and_generated_rows() {
    use crate::{
        document::OutlineDocument,
        folds::{Fold, Folds},
        mode::{LOG_MODE, MARKDOWN_MODE, ORG_MODE},
        render::{GlyphAllowance, KeywordMarkers},
    };
    let card = "* COMMENT meta\n:PROPERTIES:\n:CARD_ID:  C7\n:TODO_STATE: STARTED\n:GROUPS:   C8, C9\n:DEPENDS_ON: C10 C11\tlater C12\n:END:\n#+title: C7 — Card title\n#+TODO: TODO NEXT STARTED WAITING | DONE CANCELLED\n\n* Context\nProse with [[file:../C8/index.org][a link]], =code=, *bold*, \\alpha and a <<target>> anchor.\n* TODO Task heading\n** STARTED Nested heading :tag:\n- item one\n- [ ] checkbox item\n";
    let titled = "#+title: Distinct *title* 漢字 [[https://x.org][the link]]\nPreamble paragraph long enough to wrap at phone width, with x_{sub}, a^{sup} and \\(x+y\\).\n* DONE Heading one\n** WAITING Heading two\n*** Third level\nBody words.\n";
    let table = "* Tables\n| Name | Value with a long cell that wraps at narrow widths | n |\n|------+----------------------------------------------------+---|\n| a\tb | [[file:x][label]] café 界 | 1 |\n";
    let block = "* Blocks\n#+begin_src rust\nfn main() { let text = \"café 界\"; println!(\"{text} and a long line that must wrap at phone width\"); }\n#+end_src\n#+begin_example\n,* quoted\n#+end_example\n#+begin_quote\nQuoted prose long enough to wrap at phone width with several words in it.\n#+end_quote\n:LOGBOOK:\n- note\n:END:\n\\begin{equation}\nx = y\n\\end{equation}\n";
    let markdown = "# Markdown title\n\n> quoted text long enough to wrap at phone width with many more words here and more\n\n- item\n\n```rust\nfn x() {}\n```\n\n| a | b |\n|---|---|\n| c | d |\n";
    let log = "* INFO started\nmessage body long enough to wrap at phone width, with more words\n* WARN slow frame\n| field | value |\n|-------+-------|\n| ms    | 40    |\n";
    let path = std::path::Path::new("fixture.org");
    let generated = |text: &'static str| {
        OutlineDocument::from_generated(
            &LOG_MODE,
            crate::document::Projection::plain(std::borrow::Cow::Borrowed(text)).into(),
        )
        .unwrap()
    };
    let fixtures = [
        (
            "card",
            &ORG_MODE,
            OutlineDocument::from_source(&ORG_MODE, card, path),
        ),
        (
            "titled",
            &ORG_MODE,
            OutlineDocument::from_source(&ORG_MODE, titled, path),
        ),
        (
            "table",
            &ORG_MODE,
            OutlineDocument::from_source(&ORG_MODE, table, path),
        ),
        (
            "block",
            &ORG_MODE,
            OutlineDocument::from_source(&ORG_MODE, block, path),
        ),
        (
            "markdown",
            &MARKDOWN_MODE,
            OutlineDocument::from_source(
                &MARKDOWN_MODE,
                markdown,
                std::path::Path::new("fixture.md"),
            ),
        ),
        ("generated", &LOG_MODE, generated(log)),
    ];
    let mut allowances = std::collections::BTreeSet::new();
    let mut painted = String::new();
    for (name, mode, document) in &fixtures {
        let source: &str = document;
        // Unfolded, then every heading folded one way with every block folded.
        let headings: Vec<usize> = std::iter::once(0)
            .chain(source.match_indices('\n').map(|(at, _)| at + 1))
            .filter(|at| source[*at..].starts_with('*'))
            .collect();
        let mut variants = vec![Folds::new()];
        for fold in [Fold::Body, Fold::Children, Fold::Subtree] {
            let mut folded = Folds::new();
            for at in &headings {
                folded.set(*at, Some(fold));
            }
            for (at, _) in source.match_indices("#+begin_") {
                folded.set(at, Some(Fold::Block));
            }
            variants.push(folded);
        }
        for folds in variants {
            for width in [100, 54, 24] {
                for show_drawers in [false, true] {
                    for markers in [KeywordMarkers::Complement, KeywordMarkers::Replace] {
                        for (renderer, output) in readable_glyph_window_rows(
                            document,
                            mode,
                            width,
                            &folds,
                            show_drawers,
                            markers,
                        ) {
                            let violation = output.readable_glyph_audit(|_, allowance| {
                                allowances.insert(allowance);
                            });
                            assert_eq!(
                                violation,
                                None,
                                "{name}, {renderer}, width {width}, drawers {show_drawers}: {:?}",
                                violation.map(|glyph| output.plain_row(glyph.row))
                            );
                            painted.extend(output.plain_rows().flat_map(|row| [row, "\n"]));
                        }
                    }
                }
            }
        }
    }
    // The renderer splices no rows; only the pending indicators and the
    // LaTeX environment's frame are allowed.
    assert_eq!(
        allowances.into_iter().collect::<Vec<_>>(),
        [
            GlyphAllowance::PendingIndicator,
            GlyphAllowance::UnprovenFrame
        ]
    );
    // The title rows were painted, with the card's state.
    assert!(
        painted.contains("Title: STARTED C7 — Card title"),
        "no card Title: row painted"
    );
    assert!(
        painted.contains("Title: Distinct title 漢字 the link"),
        "no Title: row painted"
    );
    // The card rows were painted, from a value with a space-separated ID
    // list, a tab and a word that is not a card ID.
    assert!(
        painted.contains("Depends on: C10, C11 later C12"),
        "no Depends on: row painted"
    );
    // Every decoration class was painted, so the guard ran over each one.
    for glyph in ["│", "─", "↪", "⤷", "…", "↴", "🏳", "₂", "◧"] {
        assert!(painted.contains(glyph), "no {glyph} painted");
    }
}

/// `output` with `rows` spliced above it as the TUI splices leading rows:
/// no source line, no provenance, every run shifted below them.
fn readable_glyph_splice(output: &mut crate::render::RenderOutput, rows: &str) {
    let count = rows.matches('\n').count();
    for run in &mut output.provenance {
        run.rendered.start += rows.len();
        run.rendered.end += rows.len();
    }
    output.text.insert_str(0, rows);
    output
        .source_lines
        .splice(0..0, std::iter::repeat_n(None, count));
    output
        .source_first_lines
        .splice(0..0, std::iter::repeat_n(None, count));
}

#[test]
fn readable_glyph_guard_reports_unbacked_text_and_allows_no_spliced_rows() {
    use crate::{
        document::OutlineDocument,
        folds::Folds,
        mode::ORG_MODE,
        render::{GlyphAllowance, KeywordMarkers, RenderOutput, UnbackedGlyph},
    };
    let source = "* Heading\nbody words\n";
    let document =
        OutlineDocument::from_source(&ORG_MODE, source, std::path::Path::new("guard.org"));
    let fresh = || -> RenderOutput {
        let (_, mut output) = readable_glyph_window_rows(
            &document,
            &ORG_MODE,
            54,
            &Folds::new(),
            false,
            KeywordMarkers::Complement,
        )
        .swap_remove(0);
        // Unbound rows skip the panicking check, so each case can be audited.
        output.map_revision = None;
        output
    };
    let audit = |output: &RenderOutput| {
        let mut allowed = Vec::new();
        let violation =
            output.readable_glyph_audit(|row, allowance| allowed.push((row, allowance)));
        (violation, allowed)
    };
    let mut output = fresh();
    assert_eq!(
        audit(&output),
        (None, vec![(0, GlyphAllowance::PendingIndicator)])
    );

    // Readable body text that loses its copied run breaks the invariant.
    let body = source.find("body").unwrap();
    output.provenance.retain(|run| !run.source.contains(&body));
    output.index_rows();
    assert_eq!(audit(&output).0, Some(UnbackedGlyph { row: 1, glyph: 'b' }));

    // A leading row without a source is new sourceless text, the title and
    // card rows included: the renderer writes those from the file.
    for (row, glyph) in [
        ("Title: STARTED Card\n", 'T'),
        ("Summary: words\n", 'S'),
        ("Groups: C8, C9\n", 'G'),
    ] {
        let mut output = fresh();
        readable_glyph_splice(&mut output, row);
        output.index_rows();
        assert_eq!(audit(&output).0, Some(UnbackedGlyph { row: 0, glyph }));
    }

    // A label row below the first source row is unbacked too.
    let mut output = fresh();
    output.text.push_str("Title: late\n");
    output.source_lines.push(None);
    output.source_first_lines.push(None);
    output.index_rows();
    let late = output.row_count() - 1;
    assert_eq!(
        audit(&output).0,
        Some(UnbackedGlyph {
            row: late,
            glyph: 'T'
        })
    );

    // The unproven-frame allowance never reaches a block whose label is proven.
    let source = "#+begin_src sh\necho words\n#+end_src\n";
    let document =
        OutlineDocument::from_source(&ORG_MODE, source, std::path::Path::new("frame.org"));
    let (_, mut output) = readable_glyph_window_rows(
        &document,
        &ORG_MODE,
        54,
        &Folds::new(),
        false,
        KeywordMarkers::Complement,
    )
    .swap_remove(0);
    output.map_revision = None;
    let echo = source.find("echo").unwrap();
    output.provenance.retain(|run| !run.source.contains(&echo));
    output.index_rows();
    assert_eq!(
        audit(&output).0.map(|glyph| glyph.glyph),
        Some('e'),
        "{:?}",
        output.plain_rows().collect::<Vec<_>>()
    );
}

#[test]
#[should_panic(expected = "has no copied or replacement run")]
fn bound_window_rows_check_the_readable_glyph_invariant_when_indexed() {
    use crate::{document::OutlineDocument, folds::Folds, mode::ORG_MODE, render::KeywordMarkers};
    let source = "* Heading\nbody words\n";
    let document =
        OutlineDocument::from_source(&ORG_MODE, source, std::path::Path::new("guard.org"));
    let (_, mut output) = readable_glyph_window_rows(
        &document,
        &ORG_MODE,
        54,
        &Folds::new(),
        false,
        KeywordMarkers::Off,
    )
    .swap_remove(0);
    let body = source.find("body").unwrap();
    output.provenance.retain(|run| !run.source.contains(&body));
    output.index_rows();
}
