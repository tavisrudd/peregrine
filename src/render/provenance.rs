//! Producer-emitted content and appearance classification.
//! Only source-bearing kinds can supply point or cursor authority.
use std::ops::Range;
/// Copied spans are byte-linear. Replacements expose their original endpoints,
/// without asserting that any interior displayed byte exists in the source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Copied,
    Replacement,
    /// Omitted syntax is associated with an output boundary, never a cell.
    Hidden,
    /// Explicit visual chrome with no source position.
    Decoration,
    /// Producer-emitted styling bytes, never content or cursor authority.
    Appearance,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Run {
    pub(crate) kind: Kind,
    pub(crate) rendered: Range<usize>,
    pub(crate) source: Range<usize>,
}
impl Run {
    pub(crate) fn source_slice(&self, rendered: Range<usize>) -> Range<usize> {
        match self.kind {
            Kind::Copied => {
                self.source.start + rendered.start - self.rendered.start
                    ..self.source.start + rendered.end - self.rendered.start
            }
            Kind::Replacement | Kind::Hidden | Kind::Decoration | Kind::Appearance => {
                self.source.clone()
            }
        }
    }
    pub(crate) fn boundary(&self, rendered: usize, after: bool) -> usize {
        match self.kind {
            Kind::Copied => self.source.start + rendered - self.rendered.start,
            Kind::Replacement | Kind::Hidden | Kind::Decoration | Kind::Appearance => {
                if after {
                    self.source.end
                } else {
                    self.source.start
                }
            }
        }
    }
}
impl Kind {
    pub(crate) fn has_source(self) -> bool {
        matches!(self, Self::Copied | Self::Replacement | Self::Hidden)
    }
}

/// Classify intentional chrome at emission, never by filling a missing mapping.
pub(super) fn decoration_if<const RECORD: bool>(out: &mut String, runs: &mut Vec<Run>, text: &str) {
    unaddressable_if::<RECORD>(out, runs, text, Kind::Decoration);
}

/// Styling participates in conversion coverage without claiming source bytes.
pub(super) fn appearance_if<const RECORD: bool>(out: &mut String, runs: &mut Vec<Run>, text: &str) {
    unaddressable_if::<RECORD>(out, runs, text, Kind::Appearance);
}

/// Repeated layout chrome records one span and allocates no temporary string.
pub(super) fn decoration_repeat_if<const RECORD: bool>(
    out: &mut String,
    runs: &mut Vec<Run>,
    text: &str,
    count: usize,
) {
    let start = out.len();
    for _ in 0..count {
        out.push_str(text);
    }
    if RECORD && out.len() > start {
        push(
            runs,
            Run {
                kind: Kind::Decoration,
                rendered: start..out.len(),
                source: 0..0,
            },
        );
    }
}

pub(super) fn decoration_spaces_if<const RECORD: bool>(
    out: &mut String,
    runs: &mut Vec<Run>,
    count: usize,
) {
    decoration_repeat_if::<RECORD>(out, runs, " ", count);
}

fn unaddressable_if<const RECORD: bool>(
    out: &mut String,
    runs: &mut Vec<Run>,
    text: &str,
    kind: Kind,
) {
    let start = out.len();
    out.push_str(text);
    if RECORD && !text.is_empty() {
        push(
            runs,
            Run {
                kind,
                rendered: start..out.len(),
                source: 0..0,
            },
        );
    }
}

/// A replacement has real source syntax and maps only to its endpoints.
pub(super) fn replacement_if<const RECORD: bool>(
    out: &mut String,
    runs: &mut Vec<Run>,
    text: &str,
    source: Range<usize>,
) {
    let start = out.len();
    out.push_str(text);
    if RECORD && !text.is_empty() {
        push(
            runs,
            Run {
                kind: Kind::Replacement,
                rendered: start..out.len(),
                source,
            },
        );
    }
}
/// A literal heading star stays exact; a transformed bullet represents one star.
pub(super) fn heading_star_if<const RECORD: bool>(
    out: &mut String,
    runs: &mut Vec<Run>,
    glyph: &str,
    source: usize,
) {
    if glyph == "*" {
        copy_if::<RECORD>(out, runs, glyph, source);
    } else {
        replacement_if::<RECORD>(out, runs, glyph, source..source + 1);
    }
}

/// Table normalization replaces each tab by one space without moving bytes.
pub(super) fn table_tabs(runs: &[Run], source: &str, base: usize, out: &mut Vec<Run>) {
    out.clear();
    for run in runs {
        if run.kind != Kind::Copied {
            push(out, run.clone());
            continue;
        }
        let mut from = run.source.start;
        let end = run.source.end;
        while let Some(tab) = source.as_bytes()[from - base..end - base]
            .iter()
            .position(|byte| *byte == b'\t')
        {
            let tab = from + tab;
            if from < tab {
                push(
                    out,
                    Run {
                        kind: Kind::Copied,
                        rendered: run.rendered.start + from - run.source.start
                            ..run.rendered.start + tab - run.source.start,
                        source: from..tab,
                    },
                );
            }
            push(
                out,
                Run {
                    kind: Kind::Replacement,
                    rendered: run.rendered.start + tab - run.source.start
                        ..run.rendered.start + tab - run.source.start + 1,
                    source: tab..tab + 1,
                },
            );
            from = tab + 1;
        }
        if from < end {
            push(
                out,
                Run {
                    kind: Kind::Copied,
                    rendered: run.rendered.start + from - run.source.start..run.rendered.end,
                    source: from..end,
                },
            );
        }
    }
}
pub(super) fn hidden_if<const RECORD: bool>(
    runs: &mut Vec<Run>,
    rendered: usize,
    source: Range<usize>,
) {
    if RECORD && !source.is_empty() {
        push(
            runs,
            Run {
                kind: Kind::Hidden,
                rendered: rendered..rendered,
                source,
            },
        );
    }
}
/// Prefix syntax consumed by a structured writer associates to its title boundary.
pub(super) fn prefix_if<const RECORD: bool>(
    runs: &mut Vec<Run>,
    rendered: usize,
    source: Range<usize>,
) {
    if RECORD && !source.is_empty() {
        // Displayed heading stars and keywords own their visible source spans.
        // Only the remaining prefix syntax associates to the title boundary.
        let mut cursor = source.start;
        while cursor < source.end {
            let visible = runs
                .iter()
                .filter(|run| {
                    run.kind != Kind::Hidden
                        && cursor <= run.source.start
                        && run.source.end <= source.end
                        && !run.source.is_empty()
                })
                .min_by_key(|run| run.source.start)
                .map(|run| run.source.clone());
            let end = visible.as_ref().map_or(source.end, |run| run.start);
            if cursor < end {
                let at = runs.partition_point(|run| run.rendered.start < rendered);
                runs.insert(
                    at,
                    Run {
                        kind: Kind::Hidden,
                        rendered: rendered..rendered,
                        source: cursor..end,
                    },
                );
            }
            cursor = visible.map_or(source.end, |run| run.end);
        }
    }
}

/// A preserved blank source row has an explicit point, even without a glyph.
pub(super) fn blank_if<const RECORD: bool>(
    runs: &mut Vec<Run>,
    rendered: usize,
    source: Range<usize>,
) {
    if RECORD {
        push(
            runs,
            Run {
                kind: Kind::Copied,
                rendered: rendered..rendered,
                source: source.start..source.start,
            },
        );
        hidden_if::<true>(runs, rendered, source);
    }
}
pub(crate) fn push(runs: &mut Vec<Run>, run: Run) {
    if let Some(previous) = runs.last_mut().filter(|previous| {
        previous.kind == Kind::Copied
            && run.kind == Kind::Copied
            && previous.rendered.end == run.rendered.start
            && previous.source.end == run.source.start
    }) {
        previous.rendered.end = run.rendered.end;
        previous.source.end = run.source.end;
    } else {
        runs.push(run);
    }
}
/// Keep frame and styling proof while placing a fully classified output row.
pub(super) fn translate_window_classified(
    out: &mut Vec<Run>,
    sources: &[Run],
    window: Range<usize>,
    destination: usize,
) {
    let copy = Run {
        kind: Kind::Copied,
        rendered: destination..destination + window.len(),
        source: window,
    };
    compose_classified(out, &[copy], sources);
}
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
        if !source.kind.has_source() {
            continue;
        }
        let start = source.rendered.start.max(rendered.start);
        let end = source.rendered.end.min(rendered.end);
        if start < end {
            push(
                out,
                Run {
                    kind: source.kind,
                    rendered: plain + start - rendered.start..plain + end - rendered.start,
                    source: source.source_slice(start..end),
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
                kind: crate::render::provenance::Kind::Copied,
                rendered: start..out.len(),
                source: source..source + text.len(),
            },
        );
    }
}
/// Compose copied intermediate bytes with their source runs; no text matching.
pub(crate) fn compose(output: &mut Vec<Run>, copies: &[Run], sources: &[Run]) {
    for copy in copies {
        compose_one::<false>(output, copy, sources);
    }
}

/// Retain emission classifications while composing layout for coverage admission.
pub(super) fn compose_classified(output: &mut Vec<Run>, copies: &[Run], sources: &[Run]) {
    for copy in copies {
        compose_one::<true>(output, copy, sources);
    }
}

pub(super) fn compose_window_classified(
    output: &mut Vec<Run>,
    copies: &[Run],
    sources: &[Run],
    window: Range<usize>,
    destination: usize,
) {
    compose_window_visit_with::<true>(output, copies, sources, window, destination, || {});
}

#[cfg(test)]
fn compose_window_visit(
    output: &mut Vec<Run>,
    copies: &[Run],
    sources: &[Run],
    window: Range<usize>,
    destination: usize,
    visit: impl FnMut(),
) {
    compose_window_visit_with::<false>(output, copies, sources, window, destination, visit);
}

fn compose_window_visit_with<const CLASSIFIED: bool>(
    output: &mut Vec<Run>,
    copies: &[Run],
    sources: &[Run],
    window: Range<usize>,
    destination: usize,
    mut visit: impl FnMut(),
) {
    let first = copies.partition_point(|run| run.rendered.end <= window.start);
    for original in copies[first..]
        .iter()
        .take_while(|run| run.rendered.start < window.end)
    {
        visit();
        let from = original.rendered.start.max(window.start);
        let to = original.rendered.end.min(window.end);
        if from >= to {
            continue;
        }
        let copy = Run {
            kind: original.kind,
            rendered: destination + from - window.start..destination + to - window.start,
            source: original.source_slice(from..to),
        };
        compose_one::<CLASSIFIED>(output, &copy, sources);
    }
}

fn compose_one<const CLASSIFIED: bool>(output: &mut Vec<Run>, copy: &Run, sources: &[Run]) {
    if !copy.kind.has_source() {
        if CLASSIFIED {
            push(output, copy.clone());
        }
        return;
    }
    if copy.kind != Kind::Copied {
        let at = sources.partition_point(|run| run.rendered.end <= copy.source.start);
        let Some(source) = sources.get(at).filter(|run| {
            (CLASSIFIED || run.kind.has_source())
                && run.kind != Kind::Hidden
                && run.rendered.start <= copy.source.start
                && copy.source.end <= run.rendered.end
        }) else {
            return;
        };
        push(
            output,
            Run {
                kind: if source.kind.has_source() {
                    copy.kind
                } else {
                    source.kind
                },
                rendered: copy.rendered.clone(),
                source: if source.kind.has_source() {
                    source.boundary(copy.source.start, false)
                        ..source.boundary(copy.source.end, true)
                } else {
                    0..0
                },
            },
        );
        return;
    }
    let first = sources.partition_point(|run| run.rendered.end < copy.source.start);
    for source in sources[first..]
        .iter()
        .take_while(|run| run.rendered.start <= copy.source.end)
    {
        if !CLASSIFIED && !source.kind.has_source() {
            continue;
        }
        if source.kind == Kind::Hidden
            || (source.kind == Kind::Copied
                && source.rendered.is_empty()
                && source.source.is_empty())
        {
            let boundary = source.rendered.start;
            if copy.source.start <= boundary && boundary <= copy.source.end {
                let rendered = copy.rendered.start + boundary - copy.source.start;
                if source.kind == Kind::Hidden {
                    hidden_if::<true>(output, rendered, source.source.clone());
                } else {
                    push(
                        output,
                        Run {
                            kind: source.kind,
                            rendered: rendered..rendered,
                            source: source.source.clone(),
                        },
                    );
                }
            }
            continue;
        }
        let start = copy.source.start.max(source.rendered.start);
        let end = copy.source.end.min(source.rendered.end);
        if start < end {
            push(
                output,
                Run {
                    kind: source.kind,
                    rendered: copy.rendered.start + start - copy.source.start
                        ..copy.rendered.start + end - copy.source.start,
                    source: source.source_slice(start..end),
                },
            );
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
        assert!(production
            .provenance
            .iter()
            .all(|run| run.kind.has_source()));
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
        assert!(classified
            .iter()
            .filter(|run| !run.kind.has_source())
            .all(|run| run.source.is_empty()));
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
                    source,
                    width: 54,
                    color,
                    folded: &folds,
                    show_drawers: false,
                    highlight_source_blocks: false,
                    layout: ParagraphLayout::for_mode(mode),
                    literals: document.literals().view(0..source.len()),
                    todo: None,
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
                    source,
                    width,
                    color,
                    folded: &folds,
                    show_drawers: true,
                    highlight_source_blocks: false,
                    layout,
                    literals: document.literals().view(0..source.len()),
                    todo: None,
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
                            source,
                            width,
                            color,
                            folded: &folds,
                            show_drawers: false,
                            highlight_source_blocks: false,
                            layout,
                            literals: document.literals().view(0..source.len()),
                            todo: None,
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
                                if !ov_text::strip_ansi(text).trim().is_empty() {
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
                                        assert!(!crate::render::conversion::Conversion::validates_window(
                                            &output.text, &proof, start..end, source, 0,
                                        ));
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
        use crate::render::{push_formatted, WrapArena};
        let source = "long word";
        for missing in [false, true] {
            let proof = [Run {
                kind: Kind::Copied,
                rendered: 0..source.len(),
                source: 0..source.len(),
            }];
            let mut rows = WrapArena::<true>::default();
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
                    source: &source,
                    width,
                    color: false,
                    folded: &folds,
                    show_drawers: false,
                    highlight_source_blocks: false,
                    layout,
                    literals: document.literals().view(0..source.len()),
                    todo: None,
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
                                    .position_at_plain_byte(
                                        &document,
                                        0,
                                        row,
                                        display_start + offset
                                    )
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
        assert!(runs
            .iter()
            .all(|run| run.kind == Kind::Decoration && run.source.is_empty()));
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
            assert!(output
                .row_boundary_position(&document, 0, 0, false)
                .is_none());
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
        let document = OutlineDocument::from_source(
            &ORG_MODE,
            source,
            std::path::Path::new("all-producers.org"),
        );
        for width in [100, 54] {
            let input = RenderInput {
                source,
                width,
                color: true,
                folded: &Folds::new(),
                show_drawers: false,
                highlight_source_blocks: false,
                layout: ParagraphLayout::for_mode(&ORG_MODE),
                literals: document.literals().view(0..source.len()),
                todo: None,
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
                        .any(|run| run.kind == super::Kind::Hidden
                            && run.source == (comma..comma + 1))
                );
                assert!(output
                    .provenance
                    .iter()
                    .any(|run| run.kind == super::Kind::Replacement
                        && source[run.source.clone()].contains('\t')));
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
                source,
                width,
                color: true,
                folded: &folds,
                show_drawers: false,
                highlight_source_blocks: false,
                layout: ParagraphLayout::for_mode(&ORG_MODE),
                literals: document.literals().view(0..source.len()),
                todo: None,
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
            // Title insertion rebuilds row/source indices, rather than reusing
            // indices that describe the previous emitted image.
            output.text.insert_str(0, "Title\n");
            for run in &mut output.provenance {
                run.rendered.start += 6;
                run.rendered.end += 6;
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
                source,
                width,
                color: true,
                folded: &Folds::new(),
                show_drawers: false,
                highlight_source_blocks: false,
                layout: ParagraphLayout::for_mode(&ORG_MODE),
                literals: document.literals().view(0..source.len()),
                todo: None,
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
                    assert!(output
                        .provenance
                        .iter()
                        .any(|run| run.kind == super::Kind::Replacement
                            && run.source.start == source.find(syntax).unwrap()));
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
            source,
            width: 18,
            color: true,
            folded: &Folds::new(),
            show_drawers: false,
            highlight_source_blocks: false,
            layout: ParagraphLayout::for_mode(&ORG_MODE),
            literals: document.literals().view(0..source.len()),
            todo: None,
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
                .filter(
                    |run| run.kind == super::Kind::Replacement && run.source == (start..start + 2)
                )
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
        let mut rows = super::super::WrapArena::<true>::default();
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
            let document = OutlineDocument::from_source(
                &ORG_MODE,
                &source,
                std::path::Path::new("blocks.org"),
            );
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
                    source: &source,
                    width: 54,
                    color: true,
                    folded: &folds,
                    show_drawers: false,
                    highlight_source_blocks: false,
                    layout,
                    literals: document.literals().view(0..source.len()),
                    todo: None,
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
                        .find_map(|row| {
                            output.plain_row(row).find(word).map(|column| (row, column))
                        })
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
                source,
                width,
                color: true,
                folded: &Folds::new(),
                show_drawers: false,
                highlight_source_blocks: false,
                layout: ParagraphLayout::for_mode(&ORG_MODE).with_decorations(decorations),
                literals: document.literals().view(0..source.len()),
                todo: None,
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
            let document = OutlineDocument::from_source(
                &ORG_MODE,
                source,
                std::path::Path::new("link-point.org"),
            );
            let folds = Folds::new();
            for color in [false, true] {
                for reference in [false, true] {
                    let input = RenderInput {
                        source,
                        width: 100,
                        color,
                        folded: &folds,
                        show_drawers: false,
                        highlight_source_blocks: false,
                        layout: ParagraphLayout::for_mode(&ORG_MODE),
                        literals: document.literals().view(0..source.len()),
                        todo: None,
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
                    source,
                    width: 100,
                    color,
                    folded: &folds,
                    show_drawers: false,
                    highlight_source_blocks: false,
                    layout: ParagraphLayout::for_mode(&ORG_MODE),
                    literals: document.literals().view(0..source.len()),
                    todo: None,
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
            let document = OutlineDocument::from_source(
                &ORG_MODE,
                source,
                std::path::Path::new("heading.org"),
            );
            let folds = Folds::new();
            for color in [false, true] {
                for reference in [false, true] {
                    let input = RenderInput {
                        source,
                        width: 54,
                        color,
                        folded: &folds,
                        show_drawers: false,
                        highlight_source_blocks: false,
                        layout: ParagraphLayout::for_mode(&ORG_MODE),
                        literals: document.literals().view(0..source.len()),
                        todo: None,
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
                            assert_eq!(output.row_for_position(&document, 0, &position), Some(row),
                                "byte {byte}, {affinity:?}, color {color}, reference {reference}, {source:?}");
                            assert_eq!(position.byte(), byte);
                        }
                    }
                    let prefix = document.position(start, Affinity::Before).unwrap();
                    assert!(output
                        .display_boundary_for_position(&document, 0, &prefix)
                        .is_some());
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
            source,
            width: 100,
            color: true,
            folded: &folds,
            show_drawers: false,
            highlight_source_blocks: false,
            layout: ParagraphLayout::for_mode(&ORG_MODE),
            literals: document.literals().view(0..source.len()),
            todo: None,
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
            assert!(output
                .display_boundary_for_position(&document, 0, &copied)
                .is_none());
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
                source,
                width,
                color: true,
                folded: &Folds::new(),
                show_drawers: false,
                highlight_source_blocks: false,
                layout: ParagraphLayout::for_mode(&ORG_MODE),
                literals: document.literals().view(0..source.len()),
                todo: None,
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
            source,
            width: 54,
            color: true,
            folded: &Folds::new(),
            show_drawers: false,
            highlight_source_blocks: false,
            layout: ParagraphLayout::for_mode(&ORG_MODE),
            literals: document.literals().view(0..source.len()),
            todo: None,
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
            todo: None,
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
}
