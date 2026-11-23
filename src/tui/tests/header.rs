//! Linked breadcrumbs, member origins and scroll holds.

use crate::document::prepared_text::Projection;
use crate::glyph_width::visible_width;
use crate::position::Snapshot;
use crate::tui::header_line::WithHeader;
use crate::tui::motion::PointMotion;
use crate::tui::{App, SearchMode};
use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use std::{
    path::Path,
    time::{Duration, Instant},
};

#[test]
fn document_preamble_never_labels_the_header_but_a_named_heading_does() {
    use crate::tui::header_line::HEADER_HOLD;
    for width in [100, 54] {
        for (path, marker) in [("preamble.org", "*"), ("preamble.md", "#")] {
            let source = format!(
                "Preamble.\n\n{marker} Front Matter\n{}",
                "Heading body.\n".repeat(80)
            );
            let mut app = App::new(&source, Path::new(path), width, 30);
            assert!(app.outline[0].preamble);
            let now = Instant::now();
            app.cursor = 0;
            app.top = 20;
            let (text, hits) = app.with_header(|header, app| header.row(app, width, now));
            assert!(pere_text::strip_ansi(&text).is_empty());
            assert!(hits.is_empty());
            app.cursor = 40;
            let (text, hits) = app.with_header(|header, app| header.row(app, width, now));
            assert!(pere_text::strip_ansi(&text).contains("Front Matter"));
            assert_eq!(hits.len(), 1);
            app.header.note_pace(Some(now + Duration::from_secs(1)));
            app.top = 0;
            app.cursor = 0;
            app.with_header(|header, app| header.refresh(app, now));
            let (text, hits) =
                app.with_header(|header, app| header.row(app, width, now + HEADER_HOLD));
            assert!(pere_text::strip_ansi(&text).is_empty());
            assert!(hits.is_empty());
            app.header.note_pace(None);
            let mut canvas = crate::tui::canvas::Canvas::new(width, 30);
            for _ in 0..2 {
                app.draw(&mut canvas).unwrap();
            }
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                for _ in 0..20 {
                    app.with_header(|header, app| {
                        header.draw(app, &mut canvas, app.frame_layout().rects.header, now)
                    });
                }
            });
            assert_eq!(allocations, 0);
        }
    }
}

#[test]
fn document_header_holds_a_shrinking_breadcrumb_only_while_scrolling_fast() {
    use crate::tui::header_line::HEADER_HOLD;
    for (path, heading) in [("hold.org", "* "), ("hold.md", "# ")] {
        let mut source = format!("{heading}Alpha\n");
        for index in 0..80 {
            source.push_str(&format!(" Alpha body {index}\n"));
        }
        source.push_str(&format!("{heading}Beta\n Beta body\n"));
        let mut app = App::new(&source, Path::new(path), 80, 20);
        let now = Instant::now();
        let at = |millis| now + Duration::from_millis(millis);
        let refresh =
            |app: &mut App, at: Instant| app.with_header(|header, app| header.refresh(app, at));
        let labels = |app: &App| {
            app.header
                .segments()
                .iter()
                .map(|segment| pere_text::strip_ansi(&segment.2))
                .collect::<Vec<_>>()
        };
        app.move_point(50);
        assert!(refresh(&mut app, now));
        assert_eq!(labels(&app), ["Alpha"]);
        // Slow motion: the heading's row scrolls into view and the header
        // empties at once.
        app.move_point(-50);
        assert!(refresh(&mut app, at(10)));
        assert!(labels(&app).is_empty());
        app.move_point(50);
        assert!(refresh(&mut app, at(20)));
        // Fast scrolling: held for the hold, then current.
        app.header.note_pace(Some(at(10_000)));
        app.move_point(-50);
        assert!(!refresh(&mut app, at(30)));
        assert_eq!(labels(&app), ["Alpha"]);
        assert!(refresh(&mut app, at(30) + HEADER_HOLD));
        assert!(labels(&app).is_empty());
    }
}

#[test]
fn document_header_follows_point_while_scrolling_fast() {
    for (path, heading) in [("anchor.org", "* "), ("anchor.md", "# ")] {
        let mut source = format!("{heading}Alpha\n");
        for index in 0..80 {
            source.push_str(&format!(" Alpha body {index}\n"));
        }
        source.push_str(&format!("{heading}Beta\n"));
        for index in 0..80 {
            source.push_str(&format!(" Beta body {index}\n"));
        }
        let mut app = App::new(&source, Path::new(path), 80, 20);
        let now = Instant::now();
        let at = |millis| now + Duration::from_millis(millis);
        let row_of = |app: &App, line: usize| {
            app.view
                .source_lines
                .iter()
                .position(|candidate| *candidate == Some(line))
                .unwrap()
        };
        let labels = |app: &App| {
            app.header
                .segments()
                .iter()
                .map(|segment| pere_text::strip_ansi(&segment.2))
                .collect::<Vec<_>>()
        };
        // Point in Beta's body, the top row in Alpha's body (scrolling
        // up leaves point on the bottom row).
        app.cursor = row_of(&app, 120);
        app.top = row_of(&app, 40);
        app.header.note_pace(None);
        app.with_header(|header, app| header.refresh(app, now));
        assert_eq!(labels(&app), ["Beta"], "at rest follows point");
        app.header.note_pace(Some(at(100)));
        app.with_header(|header, app| header.refresh(app, at(10)));
        assert_eq!(labels(&app), ["Beta"], "fast scrolling follows point");
        assert_eq!(app.header.due(), None);
        assert!(!app.header.expire(at(100)));
    }
}

#[test]
fn prepared_header_links_keep_global_offsets_and_keyword_prefix_in_sections() {
    let text = format!(
        "Intro\n* TODO Prefix :: [[file:a.org][子-é]] [[file:b.org][same]]\n{}",
        "BODY\n".repeat(40)
    );
    let path = Path::new("/project/host.org");
    let doc = crate::document::OutlineDocument::from_source(
        &crate::document::mode::ORG_MODE,
        &text,
        path,
    );
    let base = text.find('*').unwrap();
    for width in [100, 54] {
        let mut app = App::from_document(&doc.section(base..text.len()), path, width, 30);
        app.source_byte_base = base;
        app.source_line_base = 1;
        app.reflow(width, 30);
        let row = app
            .view
            .plain_rows()
            .position(|row| row.contains("BODY"))
            .unwrap();
        app.set_point_row(row);
        app.top = row;
        let (label, _) = app.breadcrumb(width);
        assert!(pere_text::strip_ansi(&label).contains("TODO Prefix"));
        for target in ["file:a.org", "file:b.org"] {
            let (column, fact) = (0..width)
                .find_map(|column| {
                    app.header
                        .link_hit(column, &doc.revision())
                        .filter(|link| link.target == target)
                        .map(|link| (column, link))
                })
                .unwrap();
            assert_eq!(fact.offset, text.find(target).unwrap());
            assert_eq!(
                doc.origins().resolve(fact.offset).unwrap().source.path,
                path
            );
            let mouse = MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: column as u16,
                row: 0,
                modifiers: KeyModifiers::NONE,
            };
            let layout = app.frame_layout();
            let hit = app
                .header_link_hit_at_in(
                    mouse,
                    layout.header_input(crate::tui::window::MouseTarget::Window(layout.window)),
                )
                .unwrap();
            assert_eq!(hit.target, target);
            assert_eq!(hit.prepared_offset, Some(text.find(target).unwrap()));
        }
    }
}

#[test]
fn header_target_offsets_resolve_copied_member_and_historical_origins() {
    use crate::document::origins::{Mapping, Origins, Run};
    let member = "* Member :: [[file:next.org][next]]\nBODY\n";
    let prefix = "* Host\nGenerated introduction\n";
    let text = format!("{prefix}{member}");
    for revision in [None, Some("deadbeef".to_owned())] {
        let resource =
            crate::resource::ResourceData::new(member.as_bytes().to_vec(), revision.clone());
        let snapshot = std::sync::Arc::new(Snapshot {
            path: "/project/included/member.org".into(),
            resource,
        });
        let document = crate::document::OutlineDocument::from_projection(
            &crate::document::mode::ORG_MODE,
            Projection {
                anchors: Default::default(),
                appearance: Vec::new(),
                actions: Default::default(),
                text: std::borrow::Cow::Borrowed(&text),
                literals: Default::default(),
                source_spans: Vec::new(),
                origins: Some(
                    Origins::new(
                        &text,
                        vec![Run {
                            prepared: prefix.len()..text.len(),
                            source: snapshot,
                            mapping: Mapping::Copied { start: 0 },
                        }],
                    )
                    .unwrap(),
                ),
            },
        )
        .unwrap();
        let app = App::from_document(&document, Path::new("/project/host.org"), 100, 30);
        let fact = &app.outline[1].header_links.as_ref().unwrap().links[0];
        assert_eq!(fact.offset, text.find("file:next.org").unwrap());
        let origin = document.origins().resolve(fact.offset).unwrap();
        assert_eq!(
            origin.source.path,
            Path::new("/project/included/member.org")
        );
        assert_eq!(origin.offset, member.find("file:next.org").unwrap());
        assert_eq!(origin.source.resource.revision, revision);
    }
}

#[test]
fn generated_header_links_keep_explicit_org_node_targets() {
    let mut node = crate::org_node::OrgNode::new(
        None,
        crate::org_node::OrgText::from("C480 :: ")
            .with(crate::org_node::OrgInline::Link {
                target: "id:org:alpha".into(),
                label: "same".into(),
            })
            .with(" ")
            .with(crate::org_node::OrgInline::Link {
                target: "id:org:beta".into(),
                label: "same".into(),
            }),
    );
    node.body
        .push(crate::org_node::OrgBlock::Paragraph(vec!["BODY".into()]));
    let projection =
        crate::org_node::write_document("", [node], 256, crate::org_node::Spacing::Blank);
    let document = crate::document::OutlineDocument::from_projection(
        &crate::document::mode::ORG_MODE,
        projection,
    )
    .unwrap();
    let app = App::from_document(&document, Path::new("*c list*"), 100, 30);
    let facts = app.outline[0].header_links.as_ref().unwrap();
    assert_eq!(
        facts
            .links
            .iter()
            .map(|link| link.target.as_str())
            .collect::<Vec<_>>(),
        ["id:org:alpha", "id:org:beta"]
    );
    for fact in facts.links.iter() {
        assert!(document.origins().resolve(fact.offset).is_none());
    }
}

#[test]
fn header_breadcrumb_fits_and_clicks_ancestors() {
    let source = "#+TITLE: Project review\n* Root decision\n** Very long intermediate phase\n*** Current detailed heading\nBody.\n";
    let mut app = App::new(source, Path::new("x.org"), 80, 24);
    app.next_heading();
    app.next_heading();
    assert_eq!(app.buffer.title(), Some("Project review"));
    assert!(!app.show_breadcrumb());
    app.top = app
        .view
        .source_lines
        .iter()
        .position(|line| *line == Some(4))
        .unwrap()
        .saturating_sub(1);
    assert!(app.show_breadcrumb());
    let header = app.breadcrumb(80).0;
    assert!(pere_text::strip_ansi(&header).contains("Root decision"));
    assert_eq!(visible_width(&header), 80);
    let (wide, hits) = app.breadcrumb(80);
    assert_eq!(hits.len(), 2);
    assert!(pere_text::strip_ansi(&wide).contains("Root decision › Very long intermediate phase"));
    assert!(!pere_text::strip_ansi(&wide).contains("Current detailed heading"));
    assert_eq!(visible_width(&wide), 80);
    let (narrow, narrow_hits) = app.breadcrumb(24);
    let narrow_text = pere_text::strip_ansi(&narrow);
    assert_eq!(visible_width(&narrow), 24);
    assert!(narrow_text.starts_with("Root"));
    assert!(narrow_text.contains('…'));
    assert!(narrow_text.contains("Very"));
    assert_eq!(narrow_hits.len(), 2);
    assert!(!narrow_text.contains('\n'));

    let origin = app.current_mark().unwrap();
    let (handled, redraw) = app.header_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: hits[0].start as u16,
        row: 0,
        modifiers: KeyModifiers::NONE,
    });
    assert!(handled && redraw);
    assert_eq!(app.heading_at_cursor().unwrap().title, "Root decision");
    assert_eq!(*app.buffer.marks(), vec![origin]);
}

const LINKED_TITLE: &str = "* Top card\n** Context [[id:org:abc][L:26]] and *bold*\n";

fn linked_heading_app() -> App {
    let mut source = String::from(LINKED_TITLE);
    for index in 0..40 {
        source.push_str(&format!("Body line {index}\n"));
    }
    App::new(&source, Path::new("x.org"), 100, 12)
}

#[test]
fn outline_titles_show_link_labels_and_not_link_syntax() {
    let app = linked_heading_app();
    assert_eq!(app.outline[1].segments[1].1, "Context L:26 and bold");
    assert_eq!(app.outline[1].path, "Top card / Context L:26 and bold");
}

#[test]
fn header_breadcrumb_shows_link_labels() {
    for width in [100, 54] {
        let mut app = linked_heading_app();
        app.reflow(width, 12);
        app.move_point(30);
        assert!(app.show_breadcrumb());
        let text = pere_text::strip_ansi(&app.breadcrumb(width).0);
        assert!(text.contains("Context"), "{text}");
        assert!(!text.contains("[["), "{text}");
        assert!(!text.contains("id:org"), "{text}");
    }
    let mut app = linked_heading_app();
    app.move_point(30);
    let text = pere_text::strip_ansi(&app.breadcrumb(100).0);
    assert!(text.contains("Context L:26 and bold"), "{text}");
}

#[test]
fn heading_search_and_jump_match_link_labels() {
    let mut app = linked_heading_app();
    assert_eq!(app.search_candidates(SearchMode::Headings, "L:26"), [1]);
    assert!(
        app.search_candidates(SearchMode::Headings, "id:org")
            .is_empty()
    );
    let section =
        crate::target_selection::heading_source_section(LINKED_TITLE, "Context L:26").unwrap();
    assert!(section.starts_with("** Context"));
    assert!(crate::target_selection::heading_source_section(LINKED_TITLE, "id:org").is_err());
    app.enter_tree();
    let tree = app.tree_cache.as_ref().unwrap();
    let line = pere_text::strip_ansi(&tree.lines[1]);
    assert!(line.contains("Context L:26"), "{line}");
    assert!(!line.contains("[["), "{line}");
}

#[test]
fn mark_picker_context_shows_link_labels() {
    let source = "* Top [[id:org:abc][card]]\nFirst body line\n";
    let mut app = App::new(source, Path::new("x.org"), 80, 24);
    app.set_point_row(
        app.view
            .source_lines
            .iter()
            .position(|line| *line == Some(2))
            .unwrap(),
    );
    let saved = crate::tui::FileMark {
        target: crate::tui::mark_ring::ReturnTarget::Resource,
        path: Path::new("x.org").to_owned(),
        revision: None,
        mark: app.current_mark().unwrap(),
    };
    let label = crate::tui::mark_picker::mark_label(
        &saved,
        source,
        &crate::tui::source_line_offsets(source),
        &crate::document::mode::ORG_MODE,
    );
    let (_, _, context) = crate::tui::mark_picker::mark_picker_row_label(
        &crate::test_fixtures::CATALOG,
        &saved,
        &label,
        80,
        true,
        true,
        1,
    );
    assert_eq!(context, "Top card");
}

#[test]
fn header_recalls_top_level_heading_after_it_scrolls_away() {
    for (path, heading) in [
        ("x.org", "* Root decision\n"),
        ("x.md", "# Root decision\n"),
    ] {
        let mut source = String::from(heading);
        for index in 0..40 {
            source.push_str(&format!(" Body line {index}\n"));
        }
        let mut app = App::new(&source, Path::new(path), 80, 12);
        assert!(!app.show_breadcrumb());
        app.move_point(30);
        assert!(app.show_breadcrumb());
        assert!(pere_text::strip_ansi(&app.breadcrumb(80).0).contains("Root decision"));
        app.move_point(-30);
        assert!(!app.show_breadcrumb());
    }
}

#[test]
fn contents_header_stays_anchored_to_contents_with_tree_focus() {
    let mut source = String::from("* Root decision\n");
    for index in 0..30 {
        source.push_str(&format!(" Body line {index}\n"));
    }
    source.push_str("* Other decision\n");
    let mut app = App::new(&source, Path::new("x.org"), 100, 12);
    app.move_point(20);
    assert!(app.show_breadcrumb());
    let before = pere_text::strip_ansi(&app.breadcrumb(60).0);
    app.enter_tree();
    assert!(app.show_breadcrumb());
    assert_eq!(pere_text::strip_ansi(&app.breadcrumb(60).0), before);
    // Tree scroll and selection do not determine the contents header.
    let tree = app.tree_cache.as_mut().unwrap();
    tree.cursor = 1;
    tree.top = 1;
    assert!(app.show_breadcrumb());
    assert_eq!(pere_text::strip_ansi(&app.breadcrumb(60).0), before);
}

#[test]
fn preamble_header_allocation_preserves_point_and_rows_below_the_cover() {
    use crate::tui::canvas::Canvas;
    for width in [100, 54] {
        for (path, marker) in [("sticky.org", "*"), ("sticky.md", "#")] {
            let source = format!(
                "Intro one.\n\nIntro two.\n\n{marker} Root\n{}",
                "Heading body.\n\n".repeat(40)
            );
            let mut app = App::new(&source, Path::new(path), width, 30);
            // The header appears once the top row is past the heading's
            // opening line (decision-header-bof).
            let boundary = app.view.headings[0].row + 1;
            assert!(boundary > 1);
            let initial = app.frame_layout();
            assert_eq!(initial.rects.header.height, 0);
            assert_eq!(initial.rects.body.y, 0);
            let mut first = Canvas::new(width, 30);
            app.draw(&mut first).unwrap();
            assert!(first.row_text(0).contains("Intro one"));
            app.set_point_row(boundary + 4);
            app.top = boundary - 1;
            let scroll_point = app.source_point().cloned();
            app.scroll(1);
            assert_eq!(app.top, boundary);
            assert_eq!(app.frame_layout().rects.header.height, 1);
            assert_eq!(app.source_point().cloned(), scroll_point);
            app.scroll(-1);
            assert_eq!(app.top, boundary - 1);
            assert_eq!(app.frame_layout().rects.header.height, 0);
            assert_eq!(app.source_point().cloned(), scroll_point);
            app.top = boundary;
            let point = app.source_point().cloned();
            let shown = app.frame_layout();
            assert_eq!(shown.rects.header.height, 1);
            assert_eq!(shown.rects.modeline.y, initial.rects.modeline.y);
            assert_eq!(shown.echo.y, initial.echo.y);
            let mut full = Canvas::new(width, 30);
            app.draw_in(&mut full, shown.with_preview_chrome(true))
                .unwrap();
            let mut covered = Canvas::new(width, 30);
            app.draw_in(&mut covered, shown).unwrap();
            assert!(covered.row_text(0).contains("Root"));
            for row in 1..shown.rects.modeline.y {
                assert_eq!(covered.row_text(row), full.row_text(row));
            }
            assert_eq!(app.source_point().cloned(), point);
            app.top = boundary - 1;
            assert_eq!(app.frame_layout().rects.header.height, 0);
            app.top = boundary;
            app.keep_point_visible();
            assert!(app.frame_layout().rects.header.height > 0);
            let mut frame = Canvas::new(width, 30);
            for _ in 0..2 {
                app.draw(&mut frame).unwrap();
            }
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                for _ in 0..20 {
                    app.draw(&mut frame).unwrap();
                }
            });
            assert_eq!(allocations, 0);
            // A narrowed window measures from its own heading: at that
            // heading there is no header either.
            app.narrowed_to = Some(app.outline[1].offset);
            app.top = app.content_range().0;
            let narrow = app.frame_layout();
            assert_eq!(narrow.rects.header.height, 0);
            assert_eq!(narrow.content_top(app.top), app.top);
        }
        // A file that starts with a heading, or has none, shows no header at
        // its top either.
        for text in ["* Root\nBody.\n", "Just plain prose.\n"] {
            let app = App::new(text, Path::new("ordinary.org"), width, 30);
            assert_eq!(app.frame_layout().rects.header.height, 0);
            assert_eq!(app.frame_layout().content_top(0), 0);
        }
    }
}

#[test]
fn wrapped_opening_heading_remains_headerless_until_its_last_row() {
    for width in [100, 54] {
        for (path, marker) in [("wrapped.org", "*"), ("wrapped.md", "#")] {
            let heading = "Opening heading continuation ".repeat(8);
            let source = format!(
                "{marker} {heading}\n\n{}{marker} {heading}\n\n{}",
                "Body line.\n".repeat(40),
                "Second body.\n".repeat(40)
            );
            let mut app = App::new(&source, Path::new(path), width, 20);
            for index in 0..2 {
                if index == 1 {
                    app.narrowed_to = Some(app.view.headings[index].offset);
                }
                let start = app.view.headings[index].row;
                let line = app.view.source_lines[start].unwrap();
                let end = start
                    + app.view.source_lines[start..]
                        .iter()
                        .take_while(|row| **row == Some(line))
                        .count();
                assert!(end > start + 1, "{path} at {width} must wrap");
                for top in start..end {
                    app.top = top;
                    assert_eq!(
                        app.frame_layout().rects.header.height,
                        0,
                        "{path} at {width}, row {top}"
                    );
                    let expected = app.view.plain_row(top).trim_end().to_owned();
                    let mut frame = crate::tui::Canvas::new(width, 20);
                    app.draw(&mut frame).unwrap();
                    assert_eq!(
                        frame.row_text(0).trim_end(),
                        expected,
                        "{path} at {width}, row {top}"
                    );
                }
                app.top = end;
                assert_eq!(
                    app.frame_layout().rects.header.height,
                    1,
                    "{path} at {width}"
                );
            }
        }
    }
}

#[test]
fn a_page_from_the_top_keeps_point_drawn_and_the_next_line_motion_still() {
    use crate::tui::Canvas;
    use crossterm::event::{KeyCode, KeyEvent};
    // Heading-first, keyword front matter and Markdown: Space leaves the top
    // of the file, where the header appears over the first logical row.
    let body = "Heading body line.\n\n".repeat(80);
    for width in [100, 54] {
        for (path, source) in [
            ("first.org", format!("* Root\n{body}")),
            (
                "keywords.org",
                format!("#+title: Keywords\n#+startup: showall\n* Root\n{body}"),
            ),
            ("first.md", format!("# Root\n\n{body}")),
        ] {
            let mut app = App::new(&source, Path::new(path), width, 30);
            let first_drawn = |app: &mut App| {
                let mut frame = Canvas::new(width, 30);
                app.draw(&mut frame).unwrap();
                frame.row_text(app.frame_layout().rects.body.y)
            };
            app.key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
            assert!(app.top > 0, "{path} at {width}");
            assert_eq!(
                app.frame_layout().rects.header.height,
                1,
                "{path} at {width}"
            );
            assert!(
                app.window_rows().shows_point(),
                "{path} at {width}: point hidden"
            );
            let before = first_drawn(&mut app);
            app.key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
            assert!(app.window_rows().shows_point(), "{path} at {width}");
            assert_eq!(
                first_drawn(&mut app),
                before,
                "{path} at {width}: content jumped"
            );
        }
    }
}

#[test]
fn a_narrowed_document_has_no_header_at_its_heading() {
    let source = "#+title: Narrow\n* First heading\nFirst body.\n* Second\nSecond body.\n";
    let mut app = App::new(source, Path::new("narrow.org"), 80, 24);
    app.narrowed_to = Some(app.outline[1].offset);
    app.top = 0;
    assert_eq!(app.frame_layout().rects.header.height, 0);
}
