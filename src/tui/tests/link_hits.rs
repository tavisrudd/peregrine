//! Paint correspondence, literal and math exclusions, and wrapped links.

use super::support::drawn_link_targets;
use crate::navigation_target::{InitialTarget, JumpTarget};
use crate::tui::motion::PointMotion;
use crate::tui::{App, Canvas, HEADER_ROWS, elisp_string};
use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use std::path::Path;
use unicode_width::UnicodeWidthChar;

/// The contents body's first screen row: no header row at the top of the
/// file (decision-header-bof).
fn body_y(app: &App) -> usize {
    app.frame_layout().rects.body.y
}

#[test]
fn unicode_link_targets_follow_the_painted_clusters() {
    use crate::tui::buffer::PresentedLinks;
    use crate::tui::window::MouseTarget;
    for width in [100, 54] {
        for (glyph, glyph_width) in [("👨‍👩‍👧‍👦", 2), ("❤️", 2), ("👍🏽", 2), ("e\u{301}", 1)]
        {
            let source = format!("* Root\n[[#first][{glyph}]] [[#second][B]]\n");
            let mut app = App::new(&source, Path::new("clusters.org"), width, 30);
            let mut canvas = Canvas::new(width, 30);
            app.draw(&mut canvas).unwrap();
            let row = app
                .plain_rows()
                .iter()
                .position(|row| row.contains(glyph))
                .unwrap();
            let y = body_y(&app) + row;
            let find = |label: &str| {
                (0..width)
                    .find(|&column| {
                        canvas.glyph(&canvas.row(y)[column], &mut [0; 4]) == Some(label)
                    })
                    .unwrap()
            };
            let lead = find(glyph);
            let ascii = find("B");
            assert_eq!(ascii, lead + glyph_width + 1, "{glyph} at {width}");
            if glyph_width == 2 {
                assert!(canvas.row(y)[lead].is_wide_lead());
                assert!(canvas.row(y)[lead + 1].is_wide_continuation());
            }
            for (column, target, start, end) in [
                (lead, "#first", lead, lead + glyph_width),
                (ascii, "#second", ascii, ascii + 1),
            ] {
                let event = MouseEvent {
                    kind: MouseEventKind::Moved,
                    column: column as u16,
                    row: y as u16,
                    modifiers: KeyModifiers::NONE,
                };
                app.mouse(event);
                assert_eq!(
                    app.hovered_link,
                    Some((row, start, end)),
                    "{glyph} at {width}"
                );
                assert_eq!(app.link_at(event).as_deref(), Some(target));
                let activation = app
                    .presented_link(
                        MouseEvent {
                            kind: MouseEventKind::Down(MouseButton::Left),
                            ..event
                        },
                        app.frame_layout(),
                        MouseTarget::Window(app.frame_layout().window),
                    )
                    .unwrap();
                assert_eq!(activation.target, target);
            }
        }
    }
}

#[test]
fn wrapped_unicode_and_table_continuations_keep_the_painted_targets() {
    for width in [100, 54] {
        for glyph in ["👨‍👩‍👧‍👦", "❤️", "👍🏽", "e\u{301}"] {
            for table in [false, true] {
                let label = format!("{glyph} {}", "alpha ".repeat(width / 3));
                let source = if table {
                    format!(
                        "* Root\n| Left | Right |\n|------+-------|\n| [[#first][{label}]] [[#second][B]] | other |\n"
                    )
                } else {
                    format!("* Root\n[[#first][{label}]] [[#second][B]]\n")
                };
                let mut app = App::new(&source, Path::new("wrapped.org"), width, 30);
                let mut canvas = Canvas::new(width, 30);
                app.draw(&mut canvas).unwrap();
                assert!(
                    app.link_hits()
                        .iter()
                        .filter(|hit| hit.target == "#first")
                        .count()
                        > 1
                );
                let mut saw_glyph = false;
                let mut saw_ascii = false;
                for row in 0..app.view.row_count().min(app.viewport_height()) {
                    for column in 0..width {
                        let y = row + body_y(&app);
                        let painted = canvas
                            .glyph(&canvas.row(y)[column], &mut [0; 4])
                            .map(str::to_owned);
                        let target = if painted.as_deref() == Some(glyph) {
                            saw_glyph = true;
                            "#first"
                        } else if painted.as_deref() == Some("B") {
                            saw_ascii = true;
                            "#second"
                        } else {
                            continue;
                        };
                        let mouse = MouseEvent {
                            kind: MouseEventKind::Moved,
                            column: column as u16,
                            row: y as u16,
                            modifiers: KeyModifiers::NONE,
                        };
                        app.mouse(mouse);
                        assert_eq!(
                            app.link_at(mouse).as_deref(),
                            Some(target),
                            "{glyph} table={table} at {width}"
                        );
                        assert!(app.hovered_link.is_some());
                    }
                }
                assert!(
                    saw_glyph && saw_ascii,
                    "both painted labels must be checked"
                );
            }
        }
    }
}

#[test]
fn clipped_wide_link_cells_are_neither_hovered_nor_activated() {
    use crate::tui::buffer::PresentedLinks;
    use crate::tui::canvas::Rect;
    use crate::tui::window::{InputRegion, MouseTarget};
    for width in [100, 54] {
        for glyph in ["👨‍👩‍👧‍👦", "❤️", "👍🏽"] {
            let source = format!("* Root\nprefix [[#first][{glyph}]] [[#second][B]]\n");
            let mut app = App::new(&source, Path::new("clipped.org"), width, 30);
            let hit = app.link_hits()[0].clone();
            let y = hit.row + body_y(&app);
            let right = hit.start + 1;
            let mut canvas = Canvas::new(right, 30);
            app.draw(&mut canvas).unwrap();
            assert_eq!(
                canvas.glyph(&canvas.row(y)[hit.start], &mut [0; 4]),
                Some(" ")
            );
            let mut layout = app.frame_layout();
            layout.rects.body.width = right;
            let event = MouseEvent {
                kind: MouseEventKind::Moved,
                column: hit.start as u16,
                row: y as u16,
                modifiers: KeyModifiers::NONE,
            };
            let body = layout.body_input(MouseTarget::Window(layout.window));
            app.update_hover_in(event, body);
            assert!(app.hovered_link.is_none());
            assert!(
                app.presented_link(event, layout, MouseTarget::Window(layout.window))
                    .is_none()
            );
            let left = hit.start + 1;
            let visible = InputRegion {
                origin: (0, body_y(&app)),
                visible: Rect {
                    x: left,
                    y: body_y(&app),
                    width: width - left,
                    height: 20,
                },
            };
            let event = MouseEvent {
                column: left as u16,
                ..event
            };
            app.update_hover_in(event, Some(visible));
            assert!(app.hovered_link.is_none());
            assert!(app.link_at_in(event, Some(visible)).is_none());
        }
    }
}

#[test]
fn unicode_link_geometry_and_drawing_reuse_warm_storage() {
    let source =
        "* Root\n[[#family][👨‍👩‍👧‍👦]] [[#heart][❤️]] [[#skin][👍🏽]] [[#combining][é]] [[#ascii][B]]\n";
    for width in [100, 54] {
        let mut app = App::new(source, Path::new("clusters.org"), width, 30);
        let mut canvas = Canvas::new(width, 30);
        app.draw(&mut canvas).unwrap();
        app.start_search(1);
        app.search_mut().unwrap().query = "Root".into();
        app.refresh_search();
        super::support::settle_document_search(&mut app);
        let shared = app.view.clone();
        app.search_mut().unwrap().query = "Roo".into();
        app.refresh_search();
        super::support::settle_document_search(&mut app);
        assert!(std::sync::Arc::ptr_eq(&shared, &app.view));
        app.cancel_search();
        super::support::settle_document_search(&mut app);
        app.draw(&mut canvas).unwrap();
        let mut scratch = App::new(source, Path::new("clusters.org"), width, 30);
        let indexed = std::sync::Arc::get_mut(&mut scratch.view).expect("sole render owner");
        indexed.index_rows();
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..32 {
                indexed.index_rows();
                std::hint::black_box(shared.links_on(1));
                canvas.begin_frame(width, 30);
                app.draw(&mut canvas).unwrap();
            }
        });
        assert_eq!(allocations, 0);
    }
}

#[test]
fn shifted_window_mouse_hits_document_links_point_and_modeline() {
    use crate::tui::window::{FrameId, FrameLayout, PanelRequest, WindowId};
    let mut app = App::new(
        "* Root\n[[https://example.com][target]]\n\nPlain body\n** Child\nChild body\n",
        Path::new("shifted.org"),
        40,
        10,
    );
    let layout = FrameLayout::in_rect(
        FrameId(2),
        WindowId::at(3),
        crate::tui::canvas::Rect {
            x: 7,
            y: 3,
            width: 40,
            height: 10,
        },
        PanelRequest::default(),
        1,
    );
    let mut frame = Canvas::new(60, 18);
    app.draw_in(&mut frame, layout).unwrap();
    let hit = app.link_hits()[0].clone();
    let at = |kind, row: usize, column: usize| {
        layout
            .route_mouse(MouseEvent {
                kind,
                row: (3 + row) as u16,
                column: (7 + column) as u16,
                modifiers: KeyModifiers::NONE,
            })
            .unwrap()
            .event
    };
    app.mouse(at(MouseEventKind::Moved, hit.row + body_y(&app), hit.start));
    assert_eq!(app.hovered_link, Some((hit.row, hit.start, hit.end)));
    let plain_row = app
        .plain_rows()
        .iter()
        .position(|row| row.contains("Plain body"))
        .unwrap();
    app.mouse(at(
        MouseEventKind::Down(MouseButton::Left),
        plain_row + body_y(&app),
        2,
    ));
    assert_eq!(app.cursor, plain_row);
    assert!(app.hovered_link.is_none());
    let modeline = at(MouseEventKind::Down(MouseButton::Left), 8, 2);
    assert!(crate::tui::modeline_filename_hit(
        &app,
        40,
        modeline.row as usize,
        modeline.column as usize,
        layout.rects.modeline.y - layout.rects.total.y
    ));
    app.top = plain_row;
    let header_hit = app.breadcrumb(40).1[0];
    let (handled, _) = app.header_mouse(at(
        MouseEventKind::Down(MouseButton::Left),
        0,
        header_hit.start,
    ));
    assert!(handled);
    app.enter_tree();
    app.tree_mouse(at(
        MouseEventKind::Down(MouseButton::Left),
        HEADER_ROWS + 1,
        3,
    ));
    assert_eq!(app.tree_cache.as_ref().unwrap().cursor, 1);
}

#[test]
fn visible_links_map_to_screen_positions_and_hidden_links_do_not() {
    let mut app = App::new(
        "* COMMENT meta\n[[file:hidden.org][Hidden]]\n* Root\n[[file:shown.org][=Visible=]]\n",
        Path::new("x.org"),
        80,
        24,
    );
    assert_eq!(app.link_hits().len(), 1);
    let hit = &app.link_hits()[0];
    assert_eq!(hit.target, "file:shown.org");
    assert!(app.plain_rows()[hit.row].contains("Visible"));
    let event = MouseEvent {
        kind: MouseEventKind::Moved,
        column: hit.start as u16,
        row: (hit.row + body_y(&app)) as u16,
        modifiers: KeyModifiers::NONE,
    };
    let hover = (hit.row, hit.start, hit.end);
    assert!(app.mouse(event));
    assert_eq!(app.hovered_link, Some(hover));
    assert!(
        app.echo_message
            .as_deref()
            .unwrap_or("")
            .contains("file:shown.org")
    );
    app.folded.insert(app.outline[1].offset);
    app.reflow(80, 24);
    assert!(app.link_hits().is_empty());
    assert_eq!(elisp_string("a\"b\\c\n"), "\"a\\\"b\\\\c\\n\"");
}

#[test]
fn click_off_a_link_clears_the_hover() {
    let source = "* Root\n[[file:shown.org][Visible]]\n\nplain text\n";
    let mut app = App::new(source, Path::new("x.org"), 80, 24);
    let hit = app.link_hits()[0].clone();
    let top_row = body_y(&app);
    let at = |kind, column: usize, row: usize| MouseEvent {
        kind,
        column: column as u16,
        row: (row + top_row) as u16,
        modifiers: KeyModifiers::NONE,
    };
    app.mouse(at(MouseEventKind::Moved, hit.start, hit.row));
    assert_eq!(app.hovered_link, Some((hit.row, hit.start, hit.end)));
    app.mouse(at(MouseEventKind::Down(MouseButton::Left), 40, hit.row + 2));
    assert_eq!(app.hovered_link, None);
    assert_eq!(app.echo_message, None);
}

#[test]
fn markdown_code_spans_hold_no_mouse_targets() {
    let source = "# Links\n\nCode `[[f:a][fake]]` then [real](https://example.com/r), \
                      code `<<t>>` then a <<here>> target.\n\n\
                      | Form | Real |\n|---|---|\n| `[[f:b][cell]]` | [[f:c][cell link]] |\n";
    let app = App::new(source, Path::new("links.md"), 100, 24);
    let targets: Vec<_> = app.link_hits().into_iter().map(|hit| hit.target).collect();
    assert_eq!(targets, ["https://example.com/r", "#here", "f:c"]);
    let real = &app.link_hits()[0];
    assert_eq!(&app.plain_rows()[real.row][real.start..real.end], "real");
}

#[test]
fn table_cell_links_are_mouse_targets() {
    let source = "* Routes\n| Result | Required route |\n|--------+----------------|\n| Cubic | See [[#sec:proof][the proof section]]. |\n";
    let app = App::new(source, Path::new("routes.org"), 70, 24);
    assert_eq!(drawn_link_targets(source), vec!["#sec:proof"]);
    assert_eq!(app.link_hits().len(), 1);
    assert_eq!(app.link_hits()[0].target, "#sec:proof");
    assert!(app.plain_rows()[app.link_hits()[0].row].contains("the proof section"));
}

#[test]
fn links_in_org_blocks_are_mouse_targets() {
    let source = "* Routes\n#+begin_center\n| Result | [[#proof][the proof]] | [[#empty][]] |\n#+end_center\n#+begin_src sh\necho [[#other][another proof]]\n#+end_src\n";
    let app = App::new(source, Path::new("routes.org"), 90, 24);
    assert_eq!(
        drawn_link_targets(source),
        vec!["#proof", "#empty", "#other"]
    );
    assert_eq!(app.link_hits().len(), 3);
    assert_eq!(app.link_hits()[0].target, "#proof");
    assert_eq!(app.link_hits()[1].target, "#empty");
    assert_eq!(app.link_hits()[2].target, "#other");
}

/// The targets of the links `App` found in `source` (opened as `path`),
/// with the text each one covers on screen.
fn link_texts(source: &str, path: &str) -> Vec<(String, String)> {
    let app = App::new(source, Path::new(path), 100, 40);
    app.link_hits()
        .into_iter()
        .map(|hit| {
            let shown: String = app.plain_rows()[hit.row]
                .chars()
                .skip(hit.start)
                .take(hit.end - hit.start)
                .collect();
            (hit.target.clone(), shown)
        })
        .collect()
}

#[test]
fn bare_urls_in_org_prose_are_mouse_targets_at_their_columns() {
    let source = "* See https://a.org/x, now
Text https://b.org/y. And [[#c][label]] then http://d.org/z)
- item *https://e.org* and _under https://f.org_ ok <https://j.org> angle
| cell https://g.org | other |
# comment https://h.org
: fixed https://i.org
";
    // `_under https://f.org_` is no link: the URL would run into the
    // closing marker of the emphasis around it.
    let links = link_texts(source, "urls.org");
    let expected = [
        "https://a.org/x",
        "https://b.org/y",
        "#c",
        "http://d.org/z",
        "https://e.org",
        "https://j.org",
        "https://g.org",
        "https://h.org",
        "https://i.org",
    ];
    let targets: Vec<&str> = links.iter().map(|(target, _)| target.as_str()).collect();
    assert_eq!(targets, expected, "{links:?}");
    for (target, shown) in &links {
        let label = if target == "#c" { "label" } else { target };
        assert_eq!(shown, label);
    }
}

#[test]
fn bare_urls_are_not_links_inside_other_objects_or_blocks() {
    let cases = [
        "=https://a.org= and ~https://b.org~\n",
        "`https://c.org` tick\n",
        "[[https://d.org][see https://e.org]] and [[https://f.org][f]]\n",
        "#+begin_src sh\ncurl https://h.org\n#+end_src\n",
        "#+begin_example\nhttps://i.org\n#+end_example\n",
        "#+begin_quote\nhttps://j.org\n#+end_quote\n",
        ":PROPERTIES:\n:URL: https://k.org\n:END:\n",
        "\\begin{equation}\nhttps://l.org\n\\end{equation}\n",
        // The title row renders the title as body text, so its URL links.
        "#+date: https://m.org\n",
        "\\[ https://n.org \\]\n",
        "$a https://o.org b$ math\n",
        "xhttps://p.org prefixed\n",
        "ftp://q.org other scheme\n",
    ];
    for case in cases {
        let source = format!("* Head\n{case}");
        // A bracket link shows its label; a bare URL shows its target.
        let bare: Vec<_> = link_texts(&source, "no.org")
            .into_iter()
            .filter(|(target, shown)| target == shown)
            .collect();
        assert!(bare.is_empty(), "{case:?}: {bare:?}");
    }
}

#[test]
fn bare_urls_in_markdown_skip_literal_spans() {
    let source = "# Head\n\nSee https://a.org/x and `https://b.org` and [t](https://d.org) end.\n\n```sh\ncurl https://e.org\n```\n";
    let links = link_texts(source, "urls.md");
    let bare: Vec<&str> = links
        .iter()
        .filter(|(target, shown)| target == shown)
        .map(|(target, _)| target.as_str())
        .collect();
    assert_eq!(bare, ["https://a.org/x"], "{links:?}");
    assert!(
        links
            .iter()
            .any(|(target, shown)| target == "https://d.org" && shown == "t")
    );
}

#[test]
fn a_bare_url_wider_than_the_window_is_one_target() {
    let url = "https://example.org/a/very/long/path/that/cannot/fit/on/one/row/of/this/window";
    let source = format!("* Head\nSee {url} then https://b.org\n");
    let app = App::new(&source, Path::new("wrap.org"), 40, 20);
    // The word breaks at the edge, and every row of it is a hit on the
    // same whole target, reading back as the URL.
    let hits: Vec<_> = app
        .link_hits()
        .into_iter()
        .filter(|hit| hit.target == url)
        .collect();
    assert!(hits.len() > 1, "{:?}", app.plain_rows());
    let shown: String = hits
        .iter()
        .map(|hit| app.view.plain_row(hit.row)[hit.start..hit.end].trim())
        .collect();
    assert_eq!(shown, url, "{:?}", app.plain_rows());
    assert!(
        app.link_hits()
            .into_iter()
            .any(|hit| hit.target == "https://b.org")
    );
}

#[test]
fn links_skip_math_in_linear_time() {
    let source = "* Math\n\\[\n[[#inside]]\n\\]\nAfter [[#outside][out]].\n";
    assert_eq!(drawn_link_targets(source), ["#outside"]);
    // One math kind absent used to make each renderer step rescan to the
    // end. Exercise rendered link discovery so a quadratic scan restored
    // in RendererImpl::render is covered, rather than only its classifier.
    crate::alloc_count::assert_linear_time("math link scan", 4_000, |lines| {
        let mut large = String::from("* Math\n");
        for _ in 0..lines {
            large.push_str("Inline \\(x\\) and more text.\n");
        }
        large.push_str("[[#end][end]]\n");
        assert_eq!(drawn_link_targets(&large), ["#end"]);
    });
}

#[test]
fn pandoc_latex_labels_are_link_targets() {
    let source =
        "* Proof\nA calculation \\[x=1.\\label{eq:sample}\\]\nSee [[#eq:sample][the equation]].\n";
    let path = Path::new("proof.org");
    let target = crate::tui::internal_link(source, path, "#eq:sample").unwrap();
    assert!(matches!(target, Some(crate::tui::InternalLink::Here(_))));
    let app = App::new(source, path, 80, 18);
    assert!(
        app.link_hits()
            .into_iter()
            .any(|hit| hit.target == "#eq:sample" && app.plain_rows()[hit.row].contains('🏳'))
    );
}

#[test]
fn anchor_sigils_hover_with_their_own_targets() {
    let source = "* Root\nFirst <<first>> then <<second>>.\nSee [[#second][second]].\n";
    let mut app = App::new(source, Path::new("proof.org"), 80, 18);
    assert_eq!(
        app.link_hits()
            .into_iter()
            .map(|hit| hit.target)
            .collect::<Vec<_>>(),
        vec!["#first", "#second", "#second"]
    );
    let hit = app.link_hits()[1].clone();
    let event = MouseEvent {
        kind: MouseEventKind::Moved,
        column: hit.start as u16,
        row: (hit.row + body_y(&app)) as u16,
        modifiers: KeyModifiers::NONE,
    };
    assert!(app.mouse(event));
    assert_eq!(app.echo_message.as_deref(), Some("#second"));
}

/// Hovering a link echoes its target as a transient echo, which the
/// echo logger skips; an ordinary echo still logs.
#[test]
fn a_hover_echo_in_an_org_buffer_is_transient_and_stays_out_of_the_log() {
    let mut log = crate::tui::message_log::MessageLog::default();
    let mut app = App::new(
        "* Root\nSee [[#a][label]].\n<<a>>\n",
        Path::new("h.org"),
        80,
        18,
    );
    let hit = app.link_hits()[0].clone();
    assert!(app.mouse(MouseEvent {
        kind: MouseEventKind::Moved,
        column: hit.start as u16,
        row: (hit.row + body_y(&app)) as u16,
        modifiers: KeyModifiers::NONE,
    }));
    let echo = app.echo_message.as_ref().expect("the hover echoes");
    assert_eq!(&**echo, "#a");
    assert_eq!(echo.kind(), crate::tui::message_log::EchoKind::Transient);
    log.note_echo(&echo.to_string(), echo.kind());
    assert_eq!(log.entries().count(), 0, "a hover adds nothing to *log*");

    let ordinary = crate::tui::message_log::Echo::from("No child headings".to_owned());
    log.note_echo(&ordinary, ordinary.kind());
    assert_eq!(log.entries().count(), 1);
}

#[test]
fn bracketed_pandoc_link_label_targets_the_whole_link() {
    let source = "* Proof\nSee [[#eq:sample][[eq:sample]]].\n";
    let app = App::new(source, Path::new("proof.org"), 80, 18);
    assert_eq!(app.link_hits().len(), 1);
    assert_eq!(app.link_hits()[0].target, "#eq:sample");
}

#[test]
fn hidden_anchor_jump_pulses_following_visible_line() {
    let source = "* Root\nSee [[anchor][go]].\n<<anchor>>\nTarget text.\n";
    let mut app = App::new(source, Path::new("proof.org"), 80, 18);
    app.apply_initial_target(&InitialTarget::Jump(JumpTarget::Line(3)))
        .unwrap();
    app.pulse_link_target("anchor");
    assert_eq!(app.view.source_lines[app.cursor], Some(4));
    assert_eq!(app.current_mark().unwrap().source_line, 3);
    assert_eq!(
        app.source_point().unwrap().byte(),
        source.find("<<anchor>>").unwrap()
    );
    assert_eq!(app.editor_origin().unwrap().line_column(), (3, 1));
    assert_eq!(app.link_flash.as_ref().unwrap().line, 4);
    assert_eq!(app.link_flash.as_ref().unwrap().needle, "");
    app.pulse_current_line();
    assert_eq!(app.link_flash.as_ref().unwrap().line, 4);
}

#[test]
fn invisible_literal_link_does_not_shift_hover_targets() {
    let source = "* Root\n~[[#ghost][ghost]]~ and [[#real][real]].\n";
    let app = App::new(source, Path::new("proof.org"), 80, 18);
    assert_eq!(app.link_hits().len(), 1);
    assert_eq!(app.link_hits()[0].target, "#real");
}

#[test]
fn nested_math_brackets_do_not_shift_link_hover_targets() {
    let source = "* Lemma\n\\(R_{Z,\\mathrm{src}}^{\\mathrm{red}}\n=\\mathbf C[[X_d,\\sigma']]_{\\mathrm{gr}}[\\sigma^0]\\) is the ring.\nSee [[#proof][the proof]].\n";
    let app = App::new(source, Path::new("proof.org"), 100, 18);
    assert_eq!(app.link_hits().len(), 1);
    assert_eq!(app.link_hits()[0].target, "#proof");
}

#[test]
fn wrapped_block_link_keeps_the_same_mouse_target() {
    let source = "* Routes\n#+begin_quote\n[[#proof][a long description of the proof and its consequences]]\n#+end_quote\n";
    let app = App::new(source, Path::new("routes.org"), 36, 18);
    assert!(
        app.link_hits().len() >= 2,
        "wrapped link rows must all be clickable"
    );
    assert!(
        app.link_hits()
            .into_iter()
            .all(|link| link.target == "#proof")
    );
}

#[test]
fn wrapped_paragraph_link_keeps_the_same_mouse_target() {
    let source = "* Revision links\n- Historical project-root-relative Org: [[file-rev:c18f65698:deleted-historical.org][deleted historical.org from project root]]\n";
    let mut app = App::new(source, Path::new("proof.org"), 58, 18);
    let target = "file-rev:c18f65698:deleted-historical.org";
    let hits: Vec<_> = app
        .link_hits()
        .into_iter()
        .filter(|hit| hit.target == target)
        .collect();
    assert!(hits.len() >= 2, "the wrapped link must span multiple rows");
    assert!(hits.windows(2).all(|pair| pair[0].row < pair[1].row));
    let events: Vec<_> = hits
        .into_iter()
        .map(|hit| MouseEvent {
            kind: MouseEventKind::Moved,
            column: hit.start as u16,
            row: (hit.row + body_y(&app)) as u16,
            modifiers: KeyModifiers::NONE,
        })
        .collect();
    for event in &events {
        assert_eq!(app.link_at(*event).as_deref(), Some(target));
    }
    app.echo_message = Some("Link failed: target missing".to_owned().into());
    for event in events {
        assert!(app.mouse(event));
        assert_eq!(app.echo_message.as_deref(), Some(target));
        app.echo_message = Some("Link failed: target missing".to_owned().into());
    }
}

#[test]
fn reflowed_multiline_paragraph_link_keeps_target_on_each_visual_row() {
    let source = "* Finding\npatient and doctor (billed to org 144) and renamed that patient with a form\nPOST. Group users can pull whole lists; 20-35 office-subtree controllers\nrender another customer's record. Only a browser URL edit is needed, and\non this branch the GET search forms drop the argument for the user (see\n[[id:85f6c711-3f72-4cd3-9730-4444feff69f0][Scoped search pages return unscoped results]]). The top-level /order/ lists stay scoped.\n";
    for width in 55..130 {
        let app = App::new(source, Path::new("review.org"), width, 20);
        let hits: Vec<_> = app
            .link_hits()
            .into_iter()
            .filter(|hit| hit.target.starts_with("id:85f6"))
            .collect();
        let label = hits
            .iter()
            .map(|hit| app.view.plain_row(hit.row)[hit.start..hit.end].trim())
            .collect::<Vec<_>>()
            .join(" ");
        assert_eq!(
            label,
            "Scoped search pages return unscoped results",
            "width {width}: {:?} {:?}",
            app.plain_rows(),
            app.link_hits()
                .into_iter()
                .map(|hit| (hit.row, hit.start, hit.end, hit.target))
                .collect::<Vec<_>>()
        );
        for hit in hits {
            let event = MouseEvent {
                kind: MouseEventKind::Moved,
                column: hit.start as u16,
                row: (hit.row + body_y(&app)) as u16,
                modifiers: KeyModifiers::NONE,
            };
            assert_eq!(
                app.link_at(event).as_deref(),
                Some(hit.target.as_str()),
                "width {width}"
            );
        }
    }
}

#[test]
fn source_block_regex_does_not_hide_later_link_targets() {
    let source = "* Earlier\n#+begin_src sh\ngrep -E \"^\\(foo\" file\n#+end_src\n* Later\n[[file-rev:abcd1234:src/target.py::5][target]] and [[#anchor][anchor]]\n";
    let app = App::new(source, Path::new("review.org"), 80, 20);
    assert_eq!(
        app.link_hits()
            .into_iter()
            .map(|hit| hit.target)
            .collect::<Vec<_>>(),
        vec!["file-rev:abcd1234:src/target.py::5", "#anchor"]
    );
}

#[test]
fn end_of_file_keeps_five_blank_viewport_rows_without_blank_cursor_rows() {
    let source = (1..=60)
        .map(|line| format!("Line {line}\n\n"))
        .collect::<String>();
    let mut app = App::new(&source, Path::new("notes.org"), 80, 24);
    let (start, end) = app.content_range();
    let viewport = app.viewport_height();
    app.move_point(1000);
    assert_eq!(app.cursor, end - 1);
    assert_eq!(app.top, crate::tui::eof_max_top(start, end, viewport));
    assert_eq!(app.top + viewport - end, 5);
    assert!(app.cursor < end);
}

#[test]
fn wrapped_centered_table_link_keeps_the_same_mouse_target() {
    let source = "* Routes\n#+begin_center\n| Result | Route |\n|--------+-------|\n| Cubic | [[#proof][a long description of the proof and its consequences]] |\n#+end_center\n";
    let app = App::new(source, Path::new("routes.org"), 48, 20);
    assert!(
        app.link_hits().len() >= 2,
        "wrapped link rows must all be clickable"
    );
    assert!(
        app.link_hits()
            .into_iter()
            .all(|link| link.target == "#proof")
    );
}

/// A wrapped table row shows its cells side by side, so the anchor a
/// right-hand cell draws on the row's first line comes before the one a
/// left-hand cell draws on its second: each hit goes to its own name.
#[test]
fn wrapped_table_row_anchors_go_to_their_own_targets() {
    let words = "one two three four five six seven eight nine ten eleven twelve \
            thirteen fourteen fifteen sixteen seventeen eighteen nineteen twenty";
    let source = format!(
        "* Anchors\n| {words} {words} <<alpha>> | <<beta>> x |\n\
             | [[#alpha][to alpha]] | [[#beta][to beta]] |\n"
    );
    for width in [100, 54] {
        let app = App::new(&source, Path::new("anchors.org"), width, 30);
        let hits = app.link_hits();
        let place = |target: &str| {
            let hit = hits
                .iter()
                .find(|hit| hit.target == target)
                .unwrap_or_else(|| panic!("{target} at {width}: {:?}", app.plain_rows()));
            (hit.row, hit.start)
        };
        let (alpha, beta) = (place("#alpha"), place("#beta"));
        assert!(beta.0 < alpha.0, "{alpha:?} {beta:?} at {width}");
        assert!(beta.1 > alpha.1, "{alpha:?} {beta:?} at {width}");
        assert_eq!(
            app.view.plain_row(beta.0).chars().nth(beta.1),
            Some('🏳'),
            "{:?}",
            app.plain_rows()
        );
    }
}

#[test]
fn wrapped_table_row_links_open_their_own_targets() {
    let source = "* Routes\n\
| Name | Sources | Notes |\n\
|------+---------+-------|\n\
| one | [[https://one.example/a][first alpha link text]] then https://one.example/bare-url-that-wraps?q=1 and [[https://one.example/b][second beta link text]] | [[https://two.example/c][gamma link text in notes]] plus https://two.example/d?q=2 |\n\
| two | [[https://three.example/e][epsilon]] | plain |\n";
    for width in [100, 54] {
        let app = App::new(source, Path::new("routes.org"), width, 30);
        // Every hit's drawn text must belong to its own target.
        let expected = [
            ("https://one.example/a", "first alpha link text"),
            (
                "https://one.example/bare-url-that-wraps?q=1",
                "https://one.example/bare-url-that-wraps?q=1",
            ),
            ("https://one.example/b", "second beta link text"),
            ("https://two.example/c", "gamma link text in notes"),
            ("https://two.example/d?q=2", "https://two.example/d?q=2"),
            ("https://three.example/e", "epsilon"),
        ];
        for (target, text) in expected {
            let mut drawn = String::new();
            for hit in app
                .link_hits()
                .into_iter()
                .filter(|hit| hit.target == target)
            {
                let row: Vec<char> = app.view.plain_row(hit.row).chars().collect();
                let mut columns = 0;
                for ch in row {
                    let next = columns + ch.width().unwrap_or(0);
                    if columns >= hit.start && next <= hit.end {
                        drawn.push(ch);
                    }
                    columns = next;
                }
            }
            let squeezed = |text: &str| text.split_whitespace().collect::<String>();
            assert_eq!(
                squeezed(&drawn),
                squeezed(text),
                "{target} at width {width}"
            );
        }
    }
}

#[test]
fn property_drawer_links_are_rendered_and_mouse_targetable() {
    let source = "* Root\n:PROPERTIES:\n:ORIGINAL: [[* Target][Target link]]\n:END:\n* Target\n";
    let mut app = App::new(source, Path::new("x.org"), 80, 24);
    assert!(app.link_hits().is_empty());
    app.show_drawers = true;
    app.reflow(80, 24);
    assert_eq!(app.link_hits().len(), 1);
    let hit = &app.link_hits()[0];
    assert_eq!(hit.target, "* Target");
    assert!(app.plain_rows()[hit.row].contains("Target link"));
    let event = MouseEvent {
        kind: MouseEventKind::Moved,
        column: hit.start as u16,
        row: (hit.row + body_y(&app)) as u16,
        modifiers: KeyModifiers::NONE,
    };
    assert!(app.mouse(event));
    assert_eq!(app.echo_message.as_deref(), Some("* Target"));
}
