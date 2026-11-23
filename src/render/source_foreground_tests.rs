use super::*;
use crate::document::mode::ORG_MODE;
use crate::document::prepared_text::SourceFace;
use crate::document::{OutlineDocument, prepared_text::Projection};
use unicode_width::UnicodeWidthStr;

fn annotated_document() -> OutlineDocument {
    let source = "* Before\nplain\n* Plot\n#+begin_example\na界e\u{301}⠿abcdefghijklmnopqrstuvxyz\n#+end_example\n";
    let start = source.find("a界").unwrap();
    let end = source[start..].find('\n').unwrap() + start;
    let mut projection = Projection::generated(source.into(), Vec::new());
    projection.appearance.push(SourceFace {
        background: Some(faces::ORG_BLOCK),
        start,
        end,
        face: faces::LINK,
    });
    OutlineDocument::from_projection(&ORG_MODE, projection).unwrap()
}

fn render(document: &OutlineDocument, base: usize, width: usize, folds: &Folds) -> RenderOutput {
    let mut output = RenderOutput::default();
    let mut renderer = PositionRenderer::default();
    renderer.set_conversion_facts(document.conversion_facts(), base);
    renderer.render(
        &RenderInput {
            theme: crate::faces::current(),
            source: document,
            width,
            color: true,
            folded: folds,
            show_drawers: true,
            highlight_source_blocks: false,
            layout: ParagraphLayout::for_mode(&ORG_MODE),
            literals: document.literals().view(0..document.len()),
            todo: Some(document.todo_keywords()),
            meta: None,
        },
        &mut output,
    );
    output.bind_positions(document, base);
    output.index_rows();
    output.prepare_source_appearance(document, base);
    output
}

#[test]
fn action_hover_uses_copied_unicode_columns_and_rejects_padding_and_stale_rows() {
    use crate::document::actions::{ActionDocument, ActionId, ActionProvider, SourceAction};
    struct Producer;
    impl ActionProvider for Producer {
        fn prepare(
            &self,
            _: ActionId,
            _: &crate::worker::WorkerPermit,
        ) -> Result<ActionDocument, String> {
            unreachable!()
        }
    }
    let text = "#+begin_example\na界e\u{301}⠿abcdef\n#+end_example\n";
    let start = text.find("a界").unwrap();
    let end = text[start..].find('\n').unwrap() + start;
    let mut projection = Projection::plain(text.into());
    projection.actions.spans.push(SourceAction {
        start,
        end,
        id: ActionId(1),
        hover: true,
    });
    projection.actions.provider = Some(std::sync::Arc::new(Producer));
    let document = OutlineDocument::from_projection(&ORG_MODE, projection).unwrap();
    let mut output = render(&document, 0, 54, &Folds::new());
    let row = output
        .plain_rows()
        .position(|row| row.contains("a界"))
        .unwrap();
    let line = output.plain_rows().nth(row).unwrap();
    let left = UnicodeWidthStr::width(&line[..line.find("a界").unwrap()]);
    let right = left + UnicodeWidthStr::width(&text[start..end]);
    assert_eq!(output.action_hover_at(row, left), Some((left, right)));
    assert_eq!(output.action_hover_at(row, left + 2), Some((left, right)));
    assert_eq!(output.action_hover_at(row, right), None);
    if left > 0 {
        assert_eq!(output.action_hover_at(row, left - 1), None);
    }
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for column in 0..100 {
            std::hint::black_box(output.action_hover_at(row, column));
        }
    });
    assert_eq!(allocations, 0);
    let other = OutlineDocument::org("plain\n");
    output.prepare_source_appearance(&other, 0);
    assert_eq!(output.action_hover_at(row, left), None);
}

#[test]
fn copied_appearance_follows_wrapping_and_sections_without_coloring_chrome() {
    let document = annotated_document();
    for width in [14, 54, 100] {
        let mut output = render(&document, 0, width, &Folds::new());
        let before = output.text.clone();
        let provenance = output.provenance.clone();
        let mut painted = String::new();
        for row in 0..output.row_count() {
            let plain: Vec<_> = output.plain_row(row).chars().collect();
            for face in output.row_faces(row) {
                assert_eq!(face.background, Some(faces::ORG_BLOCK));
                painted.extend(&plain[face.start..face.end]);
            }
        }
        assert_eq!(painted, "a界e\u{301}⠿abcdefghijklmnopqrstuvxyz");
        assert_eq!(output.text, before);
        assert_eq!(output.provenance, provenance);
        let start = document.find("* Plot").unwrap();
        let section = document.section(start..document.len());
        let section_output = render(&section, start, width, &Folds::new());
        assert!(!section_output.row_face_spans.is_empty());
        // A different preparation cannot reuse otherwise identical ranges.
        let other = annotated_document();
        output.prepare_source_appearance(&other, 0);
        assert!(output.row_faces(0).is_empty());
        assert!(output.row_face_spans.is_empty());
    }
}

#[test]
fn hidden_folds_and_reindex_never_reuse_old_appearance() {
    let document = annotated_document();
    let mut output = render(&document, 0, 54, &Folds::new());
    assert!(!output.row_face_spans.is_empty());
    output.index_rows();
    assert!(output.row_face_spans.is_empty());
    let mut folded = Folds::new();
    folded.set(document.find("* Plot").unwrap(), Some(Fold::Subtree));
    let output = render(&document, 0, 54, &folded);
    assert!(output.row_face_spans.is_empty());
}

#[test]
fn warm_source_annotation_mapping_and_queries_allocate_nothing() {
    let document = annotated_document();
    let mut output = render(&document, 0, 14, &Folds::new());
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..100 {
            output.index_rows();
            output.prepare_source_appearance(&document, 0);
            for row in 0..output.row_count() {
                for face in output.row_faces(row) {
                    assert!(face.start < face.end);
                }
            }
        }
    });
    assert_eq!(allocations, 0);
}
