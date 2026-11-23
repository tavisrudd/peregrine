use super::*;
use crate::faces;

#[test]
fn foreground_admission_rejects_invalid_and_unsanitized_coordinates() {
    for spans in [
        vec![SourceFace {
            background: None,
            start: 0,
            end: 1,
            face: faces::LINK,
        }],
        vec![SourceFace {
            background: None,
            start: 0,
            end: 4,
            face: faces::LINK,
        }],
        vec![SourceFace {
            background: None,
            start: 2,
            end: 2,
            face: faces::LINK,
        }],
        vec![
            SourceFace {
                background: None,
                start: 0,
                end: 2,
                face: faces::LINK,
            },
            SourceFace {
                background: None,
                start: 0,
                end: 2,
                face: faces::LINK,
            },
        ],
    ] {
        let mut projection = Projection::generated("éx".into(), Vec::new());
        projection.appearance = spans;
        assert!(
            OutlineDocument::from_projection(&crate::document::mode::ORG_MODE, projection).is_err()
        );
    }
    let mut unsafe_text = Projection::generated("a\x1b[31mb".into(), Vec::new());
    unsafe_text.appearance.push(SourceFace {
        background: None,
        start: 0,
        end: 1,
        face: faces::LINK,
    });
    assert!(
        OutlineDocument::from_projection(&crate::document::mode::ORG_MODE, unsafe_text).is_err()
    );
}

#[test]
fn sections_share_canonical_appearance_with_the_prepared_revision() {
    let mut projection = Projection::generated("prefix\néx\n".into(), Vec::new());
    projection.appearance.push(SourceFace {
        background: None,
        start: 7,
        end: 9,
        face: faces::LINK,
    });
    let document =
        OutlineDocument::from_projection(&crate::document::mode::ORG_MODE, projection).unwrap();
    let section = document.section(7..document.len());
    assert_eq!(&*section, "éx\n");
    assert!(section.revision() == document.revision());
    assert!(std::ptr::eq(section.appearance(), document.appearance()));
    assert_eq!(section.appearance()[0].start, 7);
}
