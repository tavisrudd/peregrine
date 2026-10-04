//! Producer-emitted byte correspondence. Unproved output remains a gap.
use std::ops::Range;
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Run {
    pub(crate) rendered: Range<usize>,
    pub(crate) source: Range<usize>,
}
pub(super) fn push(runs: &mut Vec<Run>, run: Run) {
    if let Some(previous) = runs.last_mut().filter(|previous| {
        previous.rendered.end == run.rendered.start && previous.source.end == run.source.start
    }) {
        previous.rendered.end = run.rendered.end;
        previous.source.end = run.source.end;
    } else {
        runs.push(run);
    }
}
/// Compose a plain output segment with the colored producer map while indexing.
pub(super) fn index_segment(
    out: &mut Vec<Run>,
    sources: &[Run],
    rendered: Range<usize>,
    plain: usize,
) {
    let first = sources.partition_point(|run| run.rendered.end <= rendered.start);
    for source in sources[first..]
        .iter()
        .take_while(|run| run.rendered.start < rendered.end)
    {
        let start = source.rendered.start.max(rendered.start);
        let end = source.rendered.end.min(rendered.end);
        if start < end {
            push(
                out,
                Run {
                    rendered: plain + start - rendered.start..plain + end - rendered.start,
                    source: source.source.start + start - source.rendered.start
                        ..source.source.start + end - source.rendered.start,
                },
            );
        }
    }
}
pub(super) fn copy(out: &mut String, runs: &mut Vec<Run>, text: &str, source: usize) {
    let start = out.len();
    out.push_str(text);
    if !text.is_empty() {
        push(
            runs,
            Run {
                rendered: start..out.len(),
                source: source..source + text.len(),
            },
        );
    }
}
/// Compose copied intermediate bytes with their source runs; no text matching.
pub(super) fn compose(output: &mut Vec<Run>, copies: &[Run], sources: &[Run]) {
    for copy in copies {
        let first = sources.partition_point(|run| run.rendered.end <= copy.source.start);
        for source in sources[first..]
            .iter()
            .take_while(|run| run.rendered.start < copy.source.end)
        {
            let start = copy.source.start.max(source.rendered.start);
            let end = copy.source.end.min(source.rendered.end);
            if start < end {
                push(
                    output,
                    Run {
                        rendered: copy.rendered.start + start - copy.source.start
                            ..copy.rendered.start + end - copy.source.start,
                        source: source.source.start + start - source.rendered.start
                            ..source.source.start + end - source.rendered.start,
                    },
                );
            }
        }
    }
}

pub(super) fn copy_if<const RECORD: bool>(
    out: &mut String,
    runs: &mut Vec<Run>,
    text: &str,
    source: usize,
) {
    if RECORD {
        copy(out, runs, text, source);
    } else {
        out.push_str(text);
    }
}

#[cfg(test)]
mod tests {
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
                source,
                width,
                color: true,
                folded: &Folds::new(),
                show_drawers: false,
                highlight_source_blocks: false,
                layout: ParagraphLayout::for_mode(&ORG_MODE),
                literals: document.literals().view(0..source.len()),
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
                let other = OutlineDocument::from_source(
                    &ORG_MODE,
                    source,
                    std::path::Path::new("joined.org"),
                );
                assert!(output
                    .position_at_plain_byte(&other, 0, row, byte)
                    .is_none());
                assert!(output
                    .position_at_plain_byte(&document, 1, row, byte)
                    .is_none());
                assert_eq!(
                    document
                        .position(position.byte(), Affinity::Before)
                        .unwrap(),
                    position
                );
                let (_, allocations) = crate::alloc_count::count_allocations(|| {
                    for _ in 0..100 {
                        std::hint::black_box(
                            output.position_at_plain_byte(&document, 0, row, byte),
                        );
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
            source,
            width: 54,
            color: true,
            folded: &Folds::new(),
            show_drawers: false,
            highlight_source_blocks: false,
            layout: ParagraphLayout::for_mode(&ORG_MODE),
            literals: document.literals().view(0..source.len()),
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
            source: &large,
            width: 54,
            color: true,
            folded: &Folds::new(),
            show_drawers: false,
            highlight_source_blocks: false,
            layout: ParagraphLayout::for_mode(&ORG_MODE),
            literals: document.literals().view(0..large.len()),
        };
        let mut renderer = PositionRenderer::default();
        for _ in 0..3 {
            renderer.render(&input, &mut output);
            output.index_rows();
        }
        assert!(output.provenance.len() <= 1024 + output.row_count());
        assert!(output.provenance.len() * std::mem::size_of::<super::Run>() <= 2 * large.len());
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
}
