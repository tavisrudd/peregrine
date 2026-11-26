//! Compare recipe queries with the retained production authority before migration.

#[cfg(test)]
mod tests {

    use super::super::*;
    use crate::document::OutlineDocument;
    use crate::document::mode::ORG_MODE;
    use crate::document::prepared_text::PreparedPosition;
    use crate::position::Affinity;
    use crate::test_fixtures::CATALOG;
    use std::path::Path;

    #[test]
    fn recipe_queries_retain_content_identity_below_an_unmapped_title() {
        let source = "* Heading\nBody.\n";
        let path = Path::new("recipe-query-title.org");
        let document = OutlineDocument::from_source(CATALOG.mode_for(path), source, path);
        let folds = Folds::new();
        let input = RenderInput {
            theme: crate::faces::current(),
            source,
            width: 54,
            color: true,
            folded: &folds,
            show_drawers: false,
            highlight_source_blocks: false,
            layout: ParagraphLayout::for_mode(&ORG_MODE),
            literals: LiteralView::NONE,
            todo: None,
            meta: None,
        };
        let mut renderer = PositionRenderer::default();
        renderer.set_conversion_facts(document.conversion_facts(), 0);
        let mut output = RenderOutput::default();
        renderer.render(&input, &mut output);
        output.bind_positions(&document, 0);
        output.index_rows();
        let point = document
            .position(source.find("Body").unwrap(), Affinity::Before)
            .unwrap();
        let original = output.recipe_source_boundary(&document, 0, &point).unwrap();
        // An unmapped blank row above, which the readable-glyph guard passes.
        let title = "\n";
        output.text.insert_str(0, title);
        output.shift_position_layout(title.len());
        for run in &mut output.provenance {
            run.rendered.start += title.len();
            run.rendered.end += title.len();
        }
        output.source_first_lines.insert(0, None);
        output.source_lines.insert(0, None);
        assert!(
            output
                .recipe_source_boundary(&document, 0, &point)
                .is_none()
        );
        output.index_rows();
        assert_eq!(
            output
                .conversion_layout
                .row_authority(recipe_window(&output, 0)),
            conversion::RowAuthority::Unavailable
        );
        let shifted = output.recipe_source_boundary(&document, 0, &point).unwrap();
        assert_eq!(shifted.source, original.source);
        assert_eq!(shifted.rendered, original.rendered + title.len());
        assert_eq!(
            output
                .positioned_boundary(&document, 0, &point)
                .map(|(run, at)| (run.kind, at)),
            Some((shifted.kind, shifted.rendered))
        );
        assert_eq!(output.row_for_position(&document, 0, &point), Some(2));
    }

    fn recipe_window(output: &RenderOutput, row: usize) -> std::ops::Range<usize> {
        let (start, end) = output.index.rows[row];
        start..end + usize::from(output.text.as_bytes().get(end) == Some(&b'\n'))
    }

    #[test]
    fn global_recipe_queries_match_producer_and_visible_boundaries() {
        let fixtures = [
            "* TODO Heading\nA *styled* sentence and [[file:target][a long link label with 界 and more wrapping words]].\n\nNext paragraph.\n",
            "* Tables\n| | a long [[file:target][linked cell label with words]] | 42 |\n| missing |\n|---+---+---|\nFollowing paragraph.\n",
            "* Blocks\n#+BEGIN_EXAMPLE long-qualifier\n,* quoted 界 words words words words words\nabcdefghijk\tZ\n\n#+end_example\nFollowing paragraph.\n",
            "* Drawers\n:PROPERTIES:\n:ID: example\n\n:END:\nBefore\n[[file:x][ ]]\nAfter.\n",
            "* Math\nBefore \\alpha and $x^2$.\n\\[\nx^2 + y^2\n\\]\nAfter.\n",
        ];
        let path = Path::new("recipe-queries.org");
        for source in fixtures {
            for prefix in ["", "* Earlier\nOutside the rendered section.\n"] {
                let complete = format!("{prefix}{source}");
                let document =
                    OutlineDocument::from_source(CATALOG.mode_for(path), &complete, path);
                let base = prefix.len();
                for width in [100, 54, 18] {
                    for color in [false, true] {
                        for folded in [false, true] {
                            let mut folds = Folds::new();
                            if folded {
                                folds.set(0, Some(crate::folds::Fold::Subtree));
                            }
                            let input = RenderInput {
                                theme: crate::faces::current(),
                                source,
                                width,
                                color,
                                folded: &folds,
                                show_drawers: true,
                                highlight_source_blocks: false,
                                layout: ParagraphLayout::for_mode(&ORG_MODE),
                                literals: LiteralView::NONE,
                                todo: None,
                                meta: None,
                            };
                            let mut renderer = PositionRenderer::default();
                            renderer.set_conversion_facts(document.conversion_facts(), base);
                            let mut fused = RenderOutput::default();
                            renderer.render(&input, &mut fused);
                            let reference = render_reference_with_conversions::<true>(
                                &input,
                                Some((document.conversion_facts(), base)),
                            );
                            for mut output in [fused, reference] {
                                output.bind_positions(&document, base);
                                output.index_rows();
                                for byte in source
                                    .char_indices()
                                    .map(|(at, _)| at)
                                    .chain([source.len()])
                                {
                                    for affinity in [Affinity::Before, Affinity::After] {
                                        let position =
                                            document.position(base + byte, affinity).unwrap();
                                        let old = output
                                            .positioned_boundary(&document, base, &position)
                                            .map(|(run, at)| (run.kind, at));
                                        let new = output
                                            .recipe_source_boundary(&document, base, &position)
                                            .map(|boundary| (boundary.kind, boundary.rendered));
                                        assert_eq!(
                                            new, old,
                                            "source {source:?}, width {width}, color {color}, base {base}, byte {byte}, affinity {affinity:?}"
                                        );
                                        assert_eq!(
                                            output.row_for_position(&document, base, &position),
                                            output.row_for_position_legacy(
                                                &document, base, &position
                                            )
                                        );
                                        let old = output
                                            .nearest_visible_position_legacy(
                                                &document, base, &position,
                                            )
                                            .map(|position| (position.byte(), position.affinity()));
                                        let boundary: Option<conversion::SourceBoundary> =
                                            output.conversion_layout.nearest_visible(
                                                base + byte,
                                                affinity,
                                                &output.index.plain_segments,
                                            );
                                        let new = boundary
                                            .map(|boundary| (boundary.byte, boundary.affinity));
                                        assert_eq!(
                                            new, old,
                                            "nearest: source {source:?}, width {width}, color {color}, base {base}, byte {byte}, affinity {affinity:?}"
                                        );
                                        assert_eq!(
                                            output
                                                .nearest_visible_position(
                                                    &document, base, &position
                                                )
                                                .map(|point| (point.byte(), point.affinity())),
                                            old
                                        );
                                        for row in 0..output.row_count() {
                                            let window = recipe_window(&output, row);
                                            let old = output
                                                .plain_boundary_on_row_for_position_legacy(
                                                    &document, base, &position, row,
                                                );
                                            let new = output
                                                .conversion_layout
                                                .boundary_on_row(
                                                    window.clone(),
                                                    base + byte,
                                                    affinity,
                                                )
                                                .and_then(|boundary| {
                                                    output.plain_boundary_at(row, boundary.rendered)
                                                });
                                            assert_eq!(
                                                new, old,
                                                "row boundary: source {source:?}, width {width}, row {row}, base {base}, byte {byte}, affinity {affinity:?}"
                                            );
                                            assert_eq!(
                                                output.plain_boundary_on_row_for_position(
                                                    &document, base, &position, row
                                                ),
                                                old
                                            );
                                            assert_eq!(
                                                output.contains_position(
                                                    &document, base, row, &position
                                                ),
                                                output.contains_position_legacy(
                                                    &document, base, row, &position
                                                )
                                            );
                                            assert_eq!(
                                                output.conversion_layout.contains_on_row(
                                                    window,
                                                    base + byte,
                                                    affinity,
                                                ),
                                                output.contains_position_legacy(
                                                    &document, base, row, &position
                                                ),
                                                "row membership: source {source:?}, width {width}, row {row}, base {base}, byte {byte}, affinity {affinity:?}"
                                            );
                                        }
                                    }
                                }
                                for row in 0..output.row_count() {
                                    let window = recipe_window(&output, row);
                                    assert_ne!(
                                        output.conversion_layout.row_authority(window.clone()),
                                        conversion::RowAuthority::Unavailable,
                                        "missing row proof: {source:?}, width {width}, row {row}"
                                    );
                                    for after in [false, true] {
                                        let old = output
                                            .row_boundary_position_legacy(
                                                &document, base, row, after,
                                            )
                                            .map(|position| (position.byte(), position.affinity()));
                                        let new = output
                                            .conversion_layout
                                            .row_endpoint(
                                                window.clone(),
                                                after,
                                                &output.index.plain_segments,
                                            )
                                            .map(|boundary| (boundary.byte, boundary.affinity));
                                        assert_eq!(
                                            new, old,
                                            "row endpoint: source {source:?}, width {width}, row {row}, base {base}, after {after}"
                                        );
                                        assert_eq!(
                                            output
                                                .row_boundary_position(&document, base, row, after)
                                                .map(|point| (point.byte(), point.affinity())),
                                            old
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn recipe_query_binding_rejects_stale_identity_and_layout() {
        let source = "* Heading\nBody.\n";
        let path = Path::new("recipe-query-generation.org");
        let document = OutlineDocument::from_source(CATALOG.mode_for(path), source, path);
        let other = OutlineDocument::from_source(CATALOG.mode_for(path), source, path);
        let folds = Folds::new();
        let input = RenderInput {
            theme: crate::faces::current(),
            source,
            width: 54,
            color: false,
            folded: &folds,
            show_drawers: false,
            highlight_source_blocks: false,
            layout: ParagraphLayout::for_mode(&ORG_MODE),
            literals: LiteralView::NONE,
            todo: None,
            meta: None,
        };
        let mut renderer = PositionRenderer::default();
        renderer.set_conversion_facts(document.conversion_facts(), 0);
        let mut output = RenderOutput::default();
        renderer.render(&input, &mut output);
        // Both call orders occur in real construction and relayout.
        output.bind_positions(&document, 0);
        let point = document
            .position(source.find("Body").unwrap(), Affinity::Before)
            .unwrap();
        assert!(
            output
                .recipe_source_boundary(&document, 0, &point)
                .is_none()
        );
        output.index_rows();
        assert!(
            output
                .recipe_source_boundary(&document, 0, &point)
                .is_some()
        );
        output.bind_positions(&document, 0);
        assert!(
            output
                .recipe_source_boundary(&document, 0, &point)
                .is_some()
        );
        assert!(output.recipe_source_boundary(&other, 0, &point).is_none());
        assert!(
            output
                .recipe_source_boundary(&document, 1, &point)
                .is_none()
        );
        let generation = output.map_layout;
        output.map_layout += 1;
        assert!(
            output
                .recipe_source_boundary(&document, 0, &point)
                .is_none()
        );
        output.map_layout = generation;
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..64 {
                assert!(
                    output
                        .recipe_source_boundary(&document, 0, &point)
                        .is_some()
                );
            }
        });
        assert_eq!(allocations, 0);
        output.shift_position_layout(2);
        assert!(
            output
                .recipe_source_boundary(&document, 0, &point)
                .is_none()
        );
    }
    #[test]
    fn public_queries_reject_stale_generation_and_mutated_index() {
        let source = "* Heading\nBody.\n";
        let path = Path::new("query-stale.org");
        let document = OutlineDocument::from_source(CATALOG.mode_for(path), source, path);
        let folds = Folds::new();
        let input = RenderInput {
            theme: crate::faces::current(),
            source,
            width: 54,
            color: false,
            folded: &folds,
            show_drawers: false,
            highlight_source_blocks: false,
            layout: ParagraphLayout::for_mode(&ORG_MODE),
            literals: LiteralView::NONE,
            todo: None,
            meta: None,
        };
        let mut output = render_reference_with_conversions::<true>(
            &input,
            Some((document.conversion_facts(), 0)),
        );
        output.index_rows();
        output.bind_positions(&document, 0);
        let point = document
            .position(source.find("Body").unwrap(), Affinity::Before)
            .unwrap();
        assert!(output.row_for_position(&document, 0, &point).is_some());
        output.map_layout += 1;
        assert!(output.row_for_position(&document, 0, &point).is_none());
        assert!(
            output
                .nearest_visible_position(&document, 0, &point)
                .is_none()
        );
        assert!(
            output
                .row_boundary_position(&document, 0, 1, false)
                .is_none()
        );
        assert!(
            output
                .row_for_position_legacy(&document, 0, &point)
                .is_some()
        );
        output.map_layout -= 1;
        output.conversion_layout.shift(1);
        assert!(output.row_for_position(&document, 0, &point).is_none());
        output.bind_positions(&document, 0);
        assert_eq!(output.position_layout(), output.map_layout);
        assert!(output.row_for_position(&document, 0, &point).is_none());
    }

    #[test]
    fn markdown_and_incomplete_recipes_preserve_public_query_oracles() {
        for (path, source) in [
            (
                "query.md",
                "# Heading\nA **bold** line with [link](target).\n\n```text\na\tb\n```\n\n| left | right |\n| --- | --- |\n| cell | words |\n",
            ),
            ("query.org", "* Heading\nAlpha words.\n\nBeta words.\n"),
        ] {
            let path = Path::new(path);
            let document = OutlineDocument::from_source(CATALOG.mode_for(path), source, path);
            for width in [100, 54, 18] {
                for color in [false, true] {
                    let folds = Folds::new();
                    let input = RenderInput {
                        theme: crate::faces::current(),
                        source,
                        width,
                        color,
                        folded: &folds,
                        show_drawers: true,
                        highlight_source_blocks: false,
                        layout: ParagraphLayout::for_mode(CATALOG.mode_for(path)),
                        literals: LiteralView::NONE,
                        todo: None,
                        meta: None,
                    };
                    let mut output = render_reference_with_conversions::<true>(
                        &input,
                        Some((document.conversion_facts(), 0)),
                    );
                    output.index_rows();
                    output.bind_positions(&document, 0);
                    for incomplete in [false, true] {
                        if incomplete {
                            output.conversion_layout.clear();
                            // An admitted source-free first row cannot prove later source rows.
                            if let Some(window) = output.recipe_window(0) {
                                output.conversion_layout.register_row(window, 0);
                            }
                            output.index_rows();
                            output.bind_positions(&document, 0);
                            assert!(!output.recipe_source_complete);
                        }
                        for byte in source
                            .char_indices()
                            .map(|(at, _)| at)
                            .chain([source.len()])
                        {
                            for affinity in [Affinity::Before, Affinity::After] {
                                let point = document.position(byte, affinity).unwrap();
                                let pair = |point: Option<PreparedPosition>| {
                                    point.map(|point| (point.byte(), point.affinity()))
                                };
                                assert_eq!(
                                    pair(output.nearest_visible_position(&document, 0, &point)),
                                    pair(
                                        output
                                            .nearest_visible_position_legacy(&document, 0, &point)
                                    )
                                );
                                assert_eq!(
                                    output.row_for_position(&document, 0, &point),
                                    output.row_for_position_legacy(&document, 0, &point)
                                );
                                for row in 0..output.row_count() {
                                    assert_eq!(
                                        output.contains_position(&document, 0, row, &point),
                                        output.contains_position_legacy(&document, 0, row, &point)
                                    );
                                    assert_eq!(
                                        output.plain_boundary_on_row_for_position(
                                            &document, 0, &point, row
                                        ),
                                        output.plain_boundary_on_row_for_position_legacy(
                                            &document, 0, &point, row
                                        )
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    #[test]
    fn missing_repeated_occurrence_changes_global_affinity_and_forces_fallback() {
        let source = "a\nb\nc\n";
        let path = Path::new("query-incomplete.org");
        let document = OutlineDocument::from_source(CATALOG.mode_for(path), source, path);
        let copied = |rendered, source| provenance::Run {
            kind: provenance::Kind::Copied,
            rendered,
            source,
        };
        let mut output = RenderOutput {
            text: "a\na\nc\n".into(),
            provenance: vec![copied(0..1, 0..1), copied(2..3, 0..1), copied(4..5, 4..5)],
            ..RenderOutput::default()
        };
        let mut joined = conversion::Joined::default();
        joined.configure(
            Some(document.conversion_facts()),
            0,
            conversion::Policy {
                theme: 0,
                plain: false,
                color: false,
                markers: false,
            },
        );
        assert!(joined.admit_fragment("a", &[copied(0..1, 0..1)], source, 0));
        let first = joined.capture(&[copied(0..1, 0..1)], &mut output.conversion_layout);
        output.conversion_layout.register_row(0..2, first);
        joined.clear();
        assert!(joined.admit_fragment("c", &[copied(0..1, 4..5)], source, 0));
        let first = joined.capture(&[copied(4..5, 0..1)], &mut output.conversion_layout);
        output.conversion_layout.register_row(4..6, first);
        output.index_rows();
        output.bind_positions(&document, 0);
        assert!(!output.recipe_source_complete);
        let point = document.position(1, Affinity::After).unwrap();
        assert_eq!(
            output
                .conversion_layout
                .source_boundary(1, Affinity::After)
                .unwrap()
                .rendered,
            1
        );
        assert_eq!(
            output.positioned_boundary(&document, 0, &point).unwrap().1,
            3
        );
        assert_eq!(output.row_for_position(&document, 0, &point), Some(1));
        for row in 0..3 {
            assert_eq!(
                output.contains_position(&document, 0, row, &point),
                output.contains_position_legacy(&document, 0, row, &point)
            );
            assert_eq!(
                output.plain_boundary_on_row_for_position(&document, 0, &point, row),
                output.plain_boundary_on_row_for_position_legacy(&document, 0, &point, row)
            );
        }
        // Remove the unsupported occurrence. Disjoint admitted rows now prove the full map.
        // Its row deliberately keeps no proof, so it is indexed unbound, outside
        // the readable-glyph guard that bound window rows must pass.
        output.provenance.remove(1);
        output.map_revision = None;
        output.index_rows();
        output.bind_positions(&document, 0);
        assert!(output.recipe_source_complete);
        assert_eq!(output.row_for_position(&document, 0, &point), Some(0));
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..32 {
                assert!(output.row_for_position(&document, 0, &point).is_some());
                assert!(
                    output
                        .nearest_visible_position(&document, 0, &point)
                        .is_some()
                );
                assert!(output.contains_position(&document, 0, 0, &point));
                assert!(
                    output
                        .plain_boundary_on_row_for_position(&document, 0, &point, 0)
                        .is_some()
                );
                assert!(
                    output
                        .row_boundary_position(&document, 0, 0, false)
                        .is_some()
                );
            }
        });
        assert_eq!(allocations, 0);

        let interior = document.position(2, Affinity::Before).unwrap();
        assert!(matches!(
            output.recipe_query(&document, 0, Some(&interior), |layout| layout
                .source_boundary(2, Affinity::Before)),
            RecipeQuery::Proved(None)
        ));
        assert!(output.row_for_position(&document, 0, &interior).is_none());
    }
    #[test]
    fn sparse_recipe_boundaries_use_complete_raw_row_geometry() {
        let source = "a\n";
        let path = Path::new("query-sparse.org");
        let document = OutlineDocument::from_source(CATALOG.mode_for(path), source, path);
        let copy = provenance::Run {
            kind: provenance::Kind::Copied,
            rendered: 0..2,
            source: 0..2,
        };
        let mut output = RenderOutput {
            text: "a\nx\n".into(),
            provenance: vec![copy.clone()],
            ..RenderOutput::default()
        };
        let mut joined = conversion::Joined::default();
        joined.configure(
            Some(document.conversion_facts()),
            0,
            conversion::Policy {
                theme: 0,
                plain: false,
                color: false,
                markers: false,
            },
        );
        assert!(joined.admit_fragment(source, std::slice::from_ref(&copy), source, 0));
        let first = joined.capture(&[copy], &mut output.conversion_layout);
        output.conversion_layout.register_row(0..2, first);
        output.index_rows();
        output.bind_positions(&document, 0);
        assert!(output.recipe_source_complete);
        for affinity in [Affinity::Before, Affinity::After] {
            let point = document.position(2, affinity).unwrap();
            assert_eq!(output.row_for_position(&document, 0, &point), Some(1));
            for row in 0..2 {
                assert_eq!(
                    output.contains_position(&document, 0, row, &point),
                    output.contains_position_legacy(&document, 0, row, &point)
                );
                assert_eq!(
                    output.plain_boundary_on_row_for_position(&document, 0, &point, row),
                    output.plain_boundary_on_row_for_position_legacy(&document, 0, &point, row)
                );
            }
        }
    }
}
