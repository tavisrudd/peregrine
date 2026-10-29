use super::{
    file_link, write_document, FileSpot, OrgBlock, OrgInline, OrgNode, OrgPath, OrgText, Spacing,
    ToOrgNode,
};
use crate::folds::Folds;
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Serialize)]
struct Inner {
    rows: u32,
    took: Duration,
}

#[derive(Serialize)]
enum Trigger {
    Key { code: String },
}

#[derive(Serialize)]
struct Report {
    view_name: &'static str,
    file: OrgPath,
    tags: Vec<&'static str>,
    inner: Inner,
    trigger: Trigger,
    held: Option<String>,
}

impl ToOrgNode for Report {}

struct Custom;

impl Serialize for Custom {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str("custom")
    }
}

impl ToOrgNode for Custom {
    fn to_org_node(&self) -> OrgNode {
        OrgNode::new(Some("INFO"), "hand-written")
    }
}

#[test]
fn generated_literal_rows_hide_only_the_writer_escape_with_producer_correspondence() {
    use super::{write_blocks, StyledLine};
    let projection = write_blocks(
        &[OrgBlock::StyledLiteral(vec![StyledLine {
            text: "E99 \u{200b} user".into(),
            faces: Vec::new(),
            actions: Vec::new(),
        }])],
        100,
    );
    let literal = projection.literals.clone();
    let rendered = crate::render::render_view_with_layout(
        &projection,
        100,
        false,
        &Folds::new(),
        false,
        crate::render::ParagraphLayout::for_mode(&crate::mode::ORG_MODE),
        literal.view(0..projection.len()),
    );
    let text = rendered.text;
    assert!(text.contains("E99 \u{200b} user"), "{text:?}");
    assert_eq!(
        text.chars().filter(|c| *c == '\u{200b}').count(),
        1,
        "writer escape leaked into terminal content"
    );
}
#[test]
fn styled_action_bytes_follow_safe_literal_serialization_only() {
    use super::{write_blocks, StyledLine};
    use crate::document::actions::{ActionId, SourceAction};
    let projection = write_blocks(
        &[OrgBlock::StyledLiteral(vec![
            StyledLine {
                text: "界⠿".into(),
                faces: Vec::new(),
                actions: vec![SourceAction {
                    hover: false,
                    start: 3,
                    end: 6,
                    id: ActionId(9),
                }],
            },
            StyledLine {
                text: "unsafe\u{1b}row".into(),
                faces: Vec::new(),
                actions: vec![SourceAction {
                    hover: false,
                    start: 0,
                    end: 6,
                    id: ActionId(2),
                }],
            },
        ])],
        54,
    );
    assert_eq!(projection.actions.spans.len(), 1);
    let span = projection.actions.spans[0];
    assert_eq!(&projection.text[span.start..span.end], "⠿");
    assert_eq!(span.id, ActionId(9));
    crate::document::actions::validate_spans(&projection.text, &projection.actions.spans).unwrap();
}
#[test]
fn the_serde_fallback_lists_scalars_and_nests_structs_and_an_override_wins() {
    let report = Report {
        view_name: "contents",
        file: OrgPath {
            path: PathBuf::from("/srv/a.org"),
            line: Some(12),
        },
        tags: vec!["a", "b"],
        inner: Inner {
            rows: 3,
            took: Duration::from_micros(2500),
        },
        trigger: Trigger::Key {
            code: "C-n".to_owned(),
        },
        held: None,
    };
    let mut node = report.to_org_node();
    node.title = "Report".into();
    assert_eq!(
        write_document("", [node], 0, Spacing::Compact).text,
        "* Report\n\
             - view name: contents\n\
             - file: [[file:/srv/a.org::line:12][/srv/a.org]]\n\
             - tags: a, b\n\
             - held: none\n\
             ** inner\n- rows: 3\n- took: 2.5 ms\n\
             ** trigger: Key\n- code: C-n\n"
    );
    assert_eq!(Custom.to_org_node().title.plain(), "hand-written");
}

#[test]
fn file_links_carry_the_spot_and_fall_back_to_plain_labels() {
    let link = |p: &Path, s, l| {
        let mut writer = super::Writer {
            out: String::new(),
            literals: Vec::new(),
            appearance: Vec::new(),
            actions: Default::default(),
        };
        super::write_text(&mut writer, &file_link(p, s, l).into(), true, false);
        writer.out
    };
    let path = Path::new("/srv/a b.org");
    assert_eq!(
        link(path, None, None),
        "[[file:/srv/a b.org][/srv/a b.org]]"
    );
    assert_eq!(
        link(path, Some(FileSpot::Id("x-1")), Some("a")),
        "[[file:/srv/a b.org::id:x-1][a]]"
    );
    assert_eq!(link(Path::new("/srv/[x].org"), None, None), "/srv/[x].org");
    assert_eq!(link(Path::new("rel.org"), None, None), "rel.org");
    for spot in [None, Some(FileSpot::Line(4)), Some(FileSpot::Id("id"))] {
        assert_eq!(
            link(Path::new("/srv/a::b.org"), spot, Some("label")),
            "label"
        );
    }
    for path in ["/srv/a:b.org", "/srv/a b.org"] {
        for spot in [None, Some(FileSpot::Line(4)), Some(FileSpot::Id("id"))] {
            let OrgInline::Link { target, .. } = file_link(Path::new(path), spot, None) else {
                panic!("expected link for {path}");
            };
            assert_eq!(
                crate::file_link::parsed_file_target(&target).unwrap().1,
                path
            );
        }
    }
}

#[test]
fn nodes_serialize_with_bodies_and_children_and_escape_structure() {
    let mut node = OrgNode::new(Some("WARN"), "Title\nsecond line dropped");
    node.properties
        .push(("a key".to_owned(), "v\nw".to_owned()));
    node.body.push(OrgBlock::Paragraph(vec![
        "plain".into(),
        "* looks like a heading".into(),
        "#+end_example".into(),
        "after".into(),
    ]));
    node.body
        .push(OrgBlock::List(vec!["one".into(), "x\x1b[31m".into()]));
    node.body.push(OrgBlock::Table(vec![
        vec!["phase".into(), "ms".into()],
        vec!["a|b".into(), "1.0".into()],
    ]));
    node.children.push(OrgNode::new(None, "child"));
    assert_eq!(
        write_document("#+TODO: WARN | DONE\n", [node], 0, Spacing::Compact).text,
        "#+TODO: WARN | DONE\n\
             * WARN Title\n\
             :PROPERTIES:\n:a_key: v w\n:END:\n\
             plain\n\
             #+begin_example\n  ,* looks like a heading\n  ,#+end_example\n#+end_example\n\
             after\n\
             - one\n- x?[31m\n\
             | phase | ms |\n|-\n| a¦b | 1.0 |\n\
             ** child\n"
    );
}

#[test]
fn generated_example_rows_remain_in_one_frame_and_render_losslessly() {
    let lines = [
        "first",
        "  * heading",
        "\t#+end_example",
        ",* literal",
        "  ,,#+literal",
        "after",
    ];
    let projection = super::write_blocks(
        &[OrgBlock::Example(
            lines.iter().map(|line| (*line).into()).collect(),
        )],
        100,
    );
    assert!(
        projection.contains("    ,* heading\n   ,#+end_example\n  ,,* literal\n    ,,,#+literal\n")
    );
    for width in [54, 100] {
        let rendered = crate::render::render_view_with_layout(
            &projection,
            width,
            false,
            &Folds::new(),
            false,
            crate::render::ParagraphLayout::for_mode(&crate::mode::ORG_MODE),
            projection.literals.view(0..projection.len()),
        );
        let text = ov_text::strip_ansi(&rendered.text);
        assert_eq!(text.matches('╭').count(), 1, "{text}");
        assert_eq!(text.matches('╰').count(), 1, "{text}");
        for line in [
            "first",
            "* heading",
            "#+end_example",
            ",* literal",
            ",,#+literal",
            "after",
        ] {
            assert!(
                text.lines().any(|row| row.contains(line)),
                "missing {line}: {text}"
            );
        }
        assert!(!text.contains(",#+end_example"), "{text}");
        assert!(!text.contains(",,* literal"), "{text}");
    }
}

#[test]
fn free_text_shows_link_syntax_literally_and_typed_paths_stay_links() {
    let mut node = OrgNode::new(
        Some("INFO"),
        OrgText::from("T not a link [[https://x][y]] ").with(file_link(
            Path::new("/srv/a.org"),
            None,
            None,
        )),
    );
    node.body
        .push(OrgBlock::Paragraph(vec!["para [[https://x][y]]".into()]));
    node.body
        .push(OrgBlock::List(vec!["item [[#id]] and [[a][b]]".into()]));
    node.body.push(OrgBlock::Table(vec![
        vec!["h".into()],
        vec!["[[c][d]]".into()],
    ]));
    let source = write_document("#+TODO: INFO | DONE\n", [node], 0, Spacing::Compact);
    assert!(
        source.contains("[[file:/srv/a.org][/srv/a.org]]"),
        "{}",
        &*source
    );
    let view = crate::render::render_view_with_literals(
        &source,
        80,
        false,
        &Folds::new(),
        false,
        source.literal_view(),
    );
    let text = view.text;
    for shown in [
        "not a link [[https://x][y]] /srv/a.org",
        "para [[https://x][y]]",
        "item [[#id]] and [[a][b]]",
        "[[c][d]]",
    ] {
        assert!(
            text.replace('\u{200B}', "").contains(shown),
            "{shown}: {text}"
        );
    }
}

#[test]
fn outside_text_can_never_become_a_link() {
    let hostile = "\u{E000}file:/etc/passwd][x\u{E001} [[file:/etc/passwd][y]] [[[a]]] [";
    let mut node = OrgNode::new(None, OrgText::from(hostile).with("[[b][c]]").with("[["));
    node.body.push(OrgBlock::Paragraph(vec![OrgText::from("[")
        .with("[")
        .with(hostile)]));
    // A link whose parts the syntax cannot carry shows its label only.
    node.body.push(OrgBlock::List(vec![OrgInline::Link {
        target: "file:/a]][b".to_owned(),
        label: "[[z]]".to_owned(),
    }
    .into()]));
    let source = write_document("", [node], 0, Spacing::Compact);
    // Every `[[` in the source is a link written by the serializer, and
    // there is none: each is split by a zero-width space.
    assert!(!source.contains("[["), "{:?}", &*source);
    let view = crate::render::render_view_with_literals(
        &source,
        100,
        false,
        &Folds::new(),
        false,
        source.literal_view(),
    );
    let text = view.text.replace('\u{200B}', "");
    assert!(text.contains("[[file:/etc/passwd][y]]"), "{text}");
    assert!(text.contains("[[b][c]][["), "{text}");
    assert!(text.contains("[[z]]"), "{text}");
}

#[test]
fn blank_spacing_separates_headings_and_blocks() {
    let mut node = OrgNode::new(None, "Area");
    node.body.push(OrgBlock::Paragraph(vec!["Intro.".into()]));
    node.body
        .push(OrgBlock::Table(vec![vec!["Keys".into()], vec!["q".into()]]));
    node.children.push(OrgNode::new(None, "Detail"));
    let next = OrgNode::new(None, "Next");
    assert_eq!(
        write_document("#+title: T\n", [node, next], 0, Spacing::Blank).text,
        "#+title: T\n\n* Area\n\nIntro.\n\n| Keys |\n|-\n| q |\n\n** Detail\n\n* Next\n"
    );
}

#[test]
fn styled_literal_rows_render_without_a_frame_or_block_background() {
    use super::{write_blocks, StyledLine};
    use crate::tui::faces;
    let lines = [
        "Count  min  p50",
        "100 │        ▂█ ⠿界",
        "    └─┼──┬─",
        "#+end_example",
        "* literal heading",
        "- literal list",
    ];
    let projection = write_blocks(
        &[OrgBlock::StyledLiteral(
            lines
                .iter()
                .map(|line| StyledLine {
                    actions: Vec::new(),
                    text: (*line).into(),
                    faces: vec![crate::mode::SourceFace {
                        start: 0,
                        end: line.len(),
                        face: faces::STATS_KEY,
                        background: None,
                    }],
                })
                .collect(),
        )],
        100,
    );
    assert!(!projection.contains("#+begin_example"));
    assert_eq!(projection.appearance.len(), lines.len());
    for width in [54, 100, 200] {
        let literals = projection.literals.clone();
        let rendered = crate::render::render_view_with_layout(
            &projection,
            width,
            true,
            &crate::folds::Folds::new(),
            false,
            crate::render::ParagraphLayout::for_mode(&crate::mode::ORG_MODE),
            literals.view(0..projection.len()),
        );
        let plain = ov_text::strip_ansi(&rendered.text);
        for line in lines {
            assert!(
                plain.lines().any(|row| row.contains(line)),
                "missing {line}: {plain}"
            );
        }
        assert!(
            !plain.contains('╭') && !plain.contains('╰'),
            "unexpected frame: {plain}"
        );
        assert!(rendered.code_blocks.is_empty());
        assert!(projection
            .appearance
            .iter()
            .all(|face| face.background.is_none()));
        assert!(plain
            .lines()
            .all(|row| unicode_width::UnicodeWidthStr::width(row) <= width));
    }
    crate::document::validate_appearance(&projection, &projection.appearance).unwrap();
}

#[test]
fn styled_literal_preserves_canonical_unicode_and_structural_text() {
    use super::{write_blocks, StyledLine};
    use crate::mode::SourceFace;
    use crate::tui::faces;
    let lines = ["⠿界e\u{301}", "  ,* literal", "#+end_example"];
    let projection = write_blocks(
        &[OrgBlock::StyledLiteral(
            lines
                .iter()
                .map(|text| StyledLine {
                    actions: Vec::new(),
                    text: (*text).into(),
                    faces: vec![SourceFace {
                        background: Some(faces::ORG_BLOCK),
                        start: 0,
                        end: text.len(),
                        face: faces::LINK,
                    }],
                })
                .collect(),
        )],
        100,
    );
    assert_eq!(projection.appearance.len(), lines.len());
    assert!(projection
        .appearance
        .iter()
        .all(|span| span.background == Some(faces::ORG_BLOCK)));
    assert_eq!(
        &projection[projection.appearance[0].start..projection.appearance[0].end],
        lines[0]
    );
    assert_eq!(
        &projection[projection.appearance[1].start..projection.appearance[1].end],
        "  ,* literal"
    );
    assert_eq!(
        &projection[projection.appearance[2].start..projection.appearance[2].end],
        "#+end_example"
    );
    assert!(projection.contains("  \u{200b}#+end_example\n"));
    crate::document::validate_appearance(&projection, &projection.appearance).unwrap();
}

#[test]
fn styled_literal_discards_faces_when_line_sanitation_or_validation_changes_them() {
    use super::{write_blocks, StyledLine};
    use crate::mode::SourceFace;
    use crate::tui::faces;
    let projection = write_blocks(
        &[OrgBlock::StyledLiteral(vec![
            StyledLine {
                actions: Vec::new(),
                text: "a\tb".into(),
                faces: vec![SourceFace {
                    background: None,
                    start: 0,
                    end: 3,
                    face: faces::LINK,
                }],
            },
            StyledLine {
                actions: Vec::new(),
                text: "é".into(),
                faces: vec![SourceFace {
                    background: None,
                    start: 0,
                    end: 1,
                    face: faces::LINK,
                }],
            },
            StyledLine {
                actions: Vec::new(),
                text: "ok".into(),
                faces: vec![SourceFace {
                    background: None,
                    start: 0,
                    end: 2,
                    face: faces::LINK,
                }],
            },
        ])],
        100,
    );
    assert!(projection.contains("a b"));
    assert_eq!(projection.appearance.len(), 1);
    let face = projection.appearance[0];
    assert_eq!(&projection[face.start..face.end], "ok");
}
