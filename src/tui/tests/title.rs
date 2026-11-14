//! Card facts, title rows, correspondence and preview rendering.

use super::support::plain_rows;
use crate::tui::{App, Canvas, motion::PointMotion};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::path::Path;

#[test]
fn card_title_prefix_uses_prepared_metadata_and_standard_faces() {
    let source = "#+TITLE: A long review title that retains its original text and Unicode λ detail\n* COMMENT meta\n:PROPERTIES:\n:CARD_ID: C483\n:TODO_STATE: DONE\n:END:\n* Body\nParagraph.\n";
    for width in [100, 54] {
        let app = App::new(source, Path::new("ordinary-name.org"), width, 24);
        let title = app.rows()[0].to_owned();
        assert!(pere_text::strip_ansi(&title).starts_with("Title: DONE A long review title"));
        let mut canvas = Canvas::new(width, 1);
        canvas.text(0, 0, &title, width);
        assert!(
            canvas
                .row_text(0)
                .starts_with("Title: DONE A long review title")
        );
        assert_eq!(
            canvas.palette.rgb_of(canvas.row(0)[7].fg),
            crate::tui::faces::ORG_DONE.get().fg
        );
        assert_eq!(app.view.source_lines[0], None);
        // The long title wraps within the window instead of being cut.
        let rows = app.plain_rows();
        let body = rows.iter().position(|row| row.contains("Body")).unwrap();
        for row in &rows[..body] {
            assert!(crate::tui::label_width(row) <= width, "{width}: {row}");
            assert!(!row.contains('…'), "{width}: {row}");
        }
        assert!(rows[..body].iter().any(|row| row.contains("detail")));
        let preview = app
            .prepare_viewport_preview(false, &Default::default(), Some(1))
            .unwrap();
        assert_eq!(
            pere_text::strip_ansi(&preview.lines[0]),
            pere_text::strip_ansi(&app.rows()[0])
        );
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                std::hint::black_box(app.buffer.prepared_document().card_metadata());
            }
        });
        assert_eq!(allocations, 0, "warm fact lookup must borrow its owner");
    }
    for (property, prefix) in [
        (":TODO_STATE: FUTURE", "FUTURE "),
        (":TODO_STATE: WAITING", "WAITING "),
        (":TODO_STATE: bad\x1bstate", "bad?state "),
        ("", ""),
    ] {
        let changed = source.replace(":TODO_STATE: DONE", property);
        let app = App::new(&changed, Path::new("x.org"), 100, 24);
        let row = &app.plain_rows()[0];
        assert!(
            row.starts_with(&format!("Title: {prefix}A long")),
            "{row:?}"
        );
    }
    let ordinary = source.replace(":CARD_ID: C483\n", "");
    let app = App::new(&ordinary, Path::new("notes/C483/index.org"), 100, 24);
    assert!(app.buffer.prepared_document().card_metadata().is_none());
    assert!(pere_text::strip_ansi(&app.rows()[0]).starts_with("Title: A long"));
}

#[test]
fn warmed_card_title_relayout_has_a_bounded_prefix_cost() {
    let plain =
        "#+title: Review\n* meta\n:PROPERTIES:\n:CARD_ID: C483\n:END:\n* Body\nBody text.\n";
    let card = plain.replace(":CARD_ID: C483", ":CARD_ID: C483\n:TODO_STATE: DONE");
    let relayout_allocations = |source: &str| {
        let mut app = App::new(source, Path::new("x.org"), 100, 24);
        for width in [54, 100] {
            app.reflow(width, 24);
        }
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for width in [54, 100, 54, 100] {
                app.reflow(width, 24);
            }
        });
        allocations
    };
    let ordinary = relayout_allocations(plain);
    let card = relayout_allocations(&card);
    assert!(
        card <= ordinary + 12,
        "bounded styled-title relayout cost: ordinary={ordinary}, card={card}"
    );
    for source in [plain, &plain.replace(":CARD_ID: C483\n", "")] {
        let document = crate::document::OutlineDocument::from_source(
            &crate::mode::ORG_MODE,
            source,
            Path::new("x.org"),
        );
        document.structure();
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                std::hint::black_box(document.card_metadata());
            }
        });
        assert_eq!(allocations, 0);
    }
}

#[test]
fn card_metadata_capability_is_shared_by_native_and_generated_org() {
    let source = "#+TITLE: Review\n* meta\n:PROPERTIES:\n:CARD_ID: C483\n:TODO_STATE: STARTED\n:END:\n* Body\n";
    for mode in [&crate::mode::ORG_MODE, &crate::mode::HELP_MODE] {
        let document = crate::document::OutlineDocument::from_projection(
            mode,
            crate::document::Projection::plain(std::borrow::Cow::Borrowed(source)),
        )
        .unwrap();
        let app = App::from_document(&document, Path::new("unrelated-name"), 100, 24);
        assert_eq!(document.card_metadata().unwrap().state, Some("STARTED"));
        assert!(pere_text::strip_ansi(&app.rows()[0]).starts_with("Title: STARTED Review"));
        let body = source.find("* Body").unwrap();
        let section = document.section(body..source.len());
        assert_eq!(section.card_metadata(), document.card_metadata());
    }
    let markdown = crate::document::OutlineDocument::from_projection(
        &crate::mode::MARKDOWN_MODE,
        crate::document::Projection::plain(std::borrow::Cow::Borrowed(source)),
    )
    .unwrap();
    assert!(markdown.card_metadata().is_none());
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..100 {
            std::hint::black_box(crate::tui::with_buffer_minor_modes(
                Default::default(),
                false,
                false,
                true,
                false,
            ));
            std::hint::black_box(crate::tui::with_buffer_minor_modes(
                Default::default(),
                true,
                false,
                true,
                false,
            ));
            std::hint::black_box(crate::tui::with_buffer_minor_modes(
                Default::default(),
                false,
                false,
                false,
                false,
            ));
        }
    });
    assert_eq!(allocations, 0, "buffer-mode adapter allocated");
    assert_eq!(
        crate::tui::KeyMode::Card
            .name()
            .render(crate::command_name::NameDisplay::Qualified),
        "core/card-mode"
    );
    assert_eq!(
        crate::tui::with_buffer_minor_modes(Default::default(), false, false, true, false).as_ref(),
        [crate::tui::KeyMode::Card]
    );
    assert_eq!(
        crate::tui::with_buffer_minor_modes(Default::default(), true, false, true, false).as_ref(),
        [crate::tui::KeyMode::Card, crate::tui::KeyMode::Survey]
    );
    assert_eq!(
        crate::tui::with_buffer_minor_modes(
            crate::tui::MinorModes::from([crate::tui::KeyMode::Isearch].as_slice()),
            false,
            false,
            true,
            false
        )
        .as_ref(),
        [crate::tui::KeyMode::Isearch]
    );
}

#[test]
fn distinct_org_title_is_a_scrollable_first_row() {
    let mut distinct = App::new(
        "#+TITLE: Project review\n* Root decision\n",
        Path::new("x.org"),
        80,
        24,
    );
    assert_eq!(distinct.plain_rows()[0], "Title: Project review");
    assert!(distinct.rows()[0].contains("\x1b[38;2;137;140;145mTitle:\x1b[0m"));
    assert!(distinct.rows()[0].contains("Project review"));
    assert_eq!(distinct.view.source_lines[0], None);
    assert_eq!(distinct.view.source_first_lines[0], None);
    assert_eq!(distinct.view.headings[0].row, 1);
    distinct.top = 1;
    assert!(!distinct.rows()[distinct.top].contains("Title:"));
    let repeated = App::new(
        "#+TITLE: C1221 Provider diagnostic readout\n* TODO C1221 provider diagnostic readout\n",
        Path::new("x.org"),
        80,
        24,
    );
    assert!(!repeated.rows()[0].contains("Title:"));
}

#[test]
fn only_the_first_showing_of_a_file_logs_an_open() {
    use crate::tui::logs_open;
    use std::path::PathBuf;
    let file = Path::new("/srv/a.org");
    let recent = [PathBuf::from("/srv/b.org")];
    assert!(logs_open(false, false, false, &recent, file));
    // The first buffer is logged when read, `*log*` never, a file shown
    // before once, and a source file on landing.
    assert!(!logs_open(true, false, false, &recent, file));
    assert!(!logs_open(
        false,
        true,
        false,
        &recent,
        Path::new("*log*.org")
    ));
    assert!(!logs_open(
        false,
        false,
        false,
        &recent,
        Path::new("/srv/b.org")
    ));
    assert!(!logs_open(false, false, true, &recent, file));
}

fn assert_monotonic(lines: &[Option<usize>]) {
    let known: Vec<_> = lines.iter().copied().flatten().collect();
    assert!(
        known.windows(2).all(|pair| pair[0] <= pair[1]),
        "source lines not monotonic: {known:?}"
    );
}

const LATE_TITLE_SOURCE: &str = "Intro paragraph.\n\n#+TITLE: Late title\n\n* Alpha\n:PROPERTIES:\n:ID: alpha\n:END:\nAlpha body.\n#+begin_src sh\necho hi\n#+end_src\nSee [[https://example.com][Example]].\n* Beta\nBeta body.\n";

#[test]
fn title_row_after_body_text_keeps_source_lines_monotonic() {
    let mut app = App::new(LATE_TITLE_SOURCE, Path::new("x.org"), 80, 24);
    let rows = plain_rows(&app);
    assert_eq!(rows[0].trim_end(), "Title: Late title");
    assert_eq!(app.view.source_lines[0], None);
    assert_eq!(app.view.source_first_lines[0], None);
    assert_monotonic(&app.view.source_lines);
    assert_monotonic(&app.view.source_first_lines);
    assert_ne!(app.view.row_for_line(3), Some(0));

    let intro = rows
        .iter()
        .position(|row| row.contains("Intro paragraph"))
        .unwrap();
    assert!(intro > 0);
    app.set_point_row(intro);
    app.key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE));
    assert!(app.show_drawers);
    assert_eq!(app.cursor, intro);
    assert_eq!(app.view.source_lines[app.cursor], Some(1));
    app.key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE));
    assert_eq!(app.cursor, intro);

    let beta_body = plain_rows(&app)
        .iter()
        .position(|row| row.contains("Beta body"))
        .unwrap();
    app.set_point_row(beta_body);
    app.key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE));
    assert!(plain_rows(&app)[app.cursor].contains("Beta body"));
}

#[test]
fn title_row_shifts_headings_code_links_and_folds_together() {
    let (_, source) = crate::test_fixtures::fixture!("tests/fixtures/org-title-phone.org");
    let source = std::str::from_utf8(source).unwrap();
    let mut app = App::new(source, Path::new("phone.org"), 54, 18);
    let check = |app: &App| {
        let rows = plain_rows(app);
        assert!(rows[0].starts_with("Title: "));
        for heading in &app.view.headings {
            assert!(
                rows[heading.row].contains(&heading.title),
                "{:?} not on row {}",
                heading.title,
                heading.row
            );
        }
        assert_monotonic(&app.view.source_lines);
    };
    check(&app);
    let rows = plain_rows(&app);
    assert!(rows.iter().any(|row| row.contains("Key")));
    let block = &app.view.code_blocks[0];
    assert!(block.start_row > 0);
    assert!(
        rows[block.start_row..=block.end_row]
            .iter()
            .any(|row| row.contains("echo hi"))
    );
    let mut frame = Canvas::new(54, 18);
    app.draw(&mut frame).unwrap();
    let drawn: Vec<_> = (0..frame.height())
        .map(|row| pere_text::strip_ansi(&frame.row_text(row)))
        .collect();
    assert!(drawn.iter().any(|row| row.contains("Late title")));
    assert!(drawn.iter().any(|row| row.contains("Key")));
    assert!(drawn.iter().any(|row| row.contains("echo hi")));
    let hit = app
        .link_hits()
        .into_iter()
        .find(|hit| hit.target == "https://example.com")
        .unwrap();
    let label: String = rows[hit.row]
        .chars()
        .skip(hit.start)
        .take(hit.end - hit.start)
        .collect();
    assert_eq!(label, "Example");
    assert!(app.link_hits().into_iter().all(|hit| hit.row > 0));

    let alpha = app
        .view
        .headings
        .iter()
        .find(|heading| heading.title.contains("Alpha"))
        .unwrap()
        .offset;
    app.folded.insert(alpha);
    app.reflow(app.width, app.height);
    check(&app);
    assert!(!plain_rows(&app).iter().any(|row| row.contains("echo hi")));
    assert!(plain_rows(&app).iter().any(|row| row.contains("Beta body")));
}

#[test]
fn title_row_renders_markup_and_shortens_at_narrow_width() {
    let app = App::new(
        "#+TITLE: Read [[https://example.com][the example]] with *bold* and =code=\n* Root\n",
        Path::new("x.org"),
        80,
        24,
    );
    assert_eq!(
        plain_rows(&app)[0].trim_end(),
        "Title: Read the example with bold and code"
    );
    // The title's link is an ordinary link on its row.
    let hits = app.link_hits();
    let link = hits.iter().find(|hit| hit.row == 0).unwrap();
    assert_eq!(link.target, "https://example.com");
    assert_eq!(
        plain_rows(&app)[0]
            .chars()
            .skip(link.start)
            .take(link.end - link.start)
            .collect::<String>(),
        "the example"
    );
    assert_eq!(
        crate::render::plain_title_text("* Not a heading"),
        "* Not a heading"
    );
    assert_eq!(
        crate::render::plain_title_text("- Not a list"),
        "- Not a list"
    );
    assert_eq!(crate::render::plain_title_text("[[]]"), "");
    assert!(
        !plain_rows(&App::new(
            "#+TITLE: [[]]\n* Root\n",
            Path::new("x.org"),
            80,
            24
        ))[0]
            .contains("Title:")
    );

    let wide_title = format!("{}end", "Wide title words ".repeat(8));
    assert!(wide_title.len() > 130);
    let wide = App::new(
        &format!("#+TITLE: {wide_title}\n* Root\n"),
        Path::new("x.org"),
        200,
        18,
    );
    assert_eq!(
        plain_rows(&wide)[0].trim_end(),
        format!("Title: {}", wide_title.trim_end())
    );

    let long = format!(
        "#+TITLE: {}\n* Root\nBody.\n",
        "Long title words ".repeat(8)
    );
    for width in [21, 30, 54] {
        let app = App::new(&long, Path::new("x.org"), width, 18);
        let rows = plain_rows(&app);
        assert!(rows[0].starts_with("Title: Long title"), "{rows:?}");
        let title: Vec<_> = rows
            .iter()
            .take_while(|row| !row.contains("Root"))
            .collect();
        assert!(title.len() > 1, "a long title wraps: {rows:?}");
        for row in &title {
            assert!(!row.contains('…'), "{row}");
            assert!(
                crate::tui::label_width(row.trim_end()) <= crate::tui::window::render_width(width)
            );
        }
    }
}

#[test]
fn title_row_preview_and_full_render_agree() {
    // The title row's bytes must be inside the preview slice for it to
    // show there; a title line far below the top is outside it.
    let body = "Body text that fills the preview window.\n".repeat(2000);
    let source = format!("* Alpha\n#+TITLE: Near title\n{body}");
    assert!(source.len() > 64 * 1024);
    let app = App::new(&source, Path::new("x.org"), 80, 22);
    assert!(plain_rows(&app)[0].starts_with("Title: Near title"));
    let preview = app
        .prepare_viewport_preview(false, &Default::default(), Some(3))
        .unwrap();
    assert_eq!(preview.lines.len().min(20), 20);
    for row in 0..20 {
        assert_eq!(
            pere_text::strip_ansi(&preview.lines[row]),
            plain_rows(&app)[row],
            "row {row}"
        );
        assert_eq!(preview.source_lines[row], app.view.source_lines[row]);
    }
    assert_eq!(
        preview.source_lines[preview.cursor],
        app.view
            .first_row_at_or_after(3)
            .and_then(|row| app.view.source_lines[row])
    );

    let earlier = "* Earlier\nEarlier body.\n".repeat(50);
    let section = "* Target\n#+TITLE: Doc title\nTarget body.\n";
    let mut narrowed = App::new(section, Path::new("x.org"), 80, 22);
    narrowed.source_byte_base = earlier.len();
    narrowed.source_line_base = earlier.lines().count();
    narrowed.reflow(narrowed.width, narrowed.height);
    let rows = plain_rows(&narrowed);
    assert!(rows[0].contains("Target"));
    let preview = narrowed
        .prepare_viewport_preview(false, &Default::default(), Some(3))
        .unwrap();
    assert_eq!(
        preview
            .lines
            .iter()
            .map(|line| pere_text::strip_ansi(line))
            .collect::<Vec<_>>(),
        rows
    );
    assert_eq!(preview.source_lines, narrowed.view.source_lines);
}

#[test]
fn viewport_preview_keeps_long_blocks_whole() {
    let block = |name: &str| {
        let mut text = String::from("#+begin_src rust\n");
        for index in 0..1000 {
            text.push_str(&format!("let {name}_{index} = {index};\n"));
        }
        text.push_str("#+end_src\n");
        text
    };
    let prefix = |lines: usize| {
        let mut text = String::from("* Alpha\n");
        for index in 0..lines {
            text.push_str(&format!("Prose {index}.\n"));
        }
        text
    };
    // The preview ends 5 screens and 100 lines below the anchor; a block
    // starting on screen is far longer than that.
    for (lead, on_screen) in [(3, true), (150, false)] {
        let source = format!("{}{}Tail.\n", prefix(lead), block("x"));
        let mut app = App::new(&source, Path::new("blocks.org"), 80, 22);
        app.top = 0;
        let preview = app
            .prepare_viewport_preview(false, &Default::default(), Some(2))
            .unwrap();
        let block_start = source.find("#+begin_src").unwrap();
        let block_end = source.find("Tail.").unwrap();
        if on_screen {
            assert_eq!(preview.source_end, block_end, "extends to the block's end");
            assert_eq!(preview.code_blocks.len(), 1);
        } else {
            assert_eq!(preview.source_end, block_start, "ends before the block");
            assert!(preview.code_blocks.is_empty());
        }
        let rows = preview
            .lines
            .iter()
            .map(|line| pere_text::strip_ansi(line))
            .collect::<Vec<_>>();
        assert!(
            !rows.iter().any(|row| row.contains("begin_src")),
            "no unterminated block marker is drawn as text"
        );
    }
}

#[test]
fn title_row_preview_from_the_top_keeps_title_and_cursor() {
    let body = "Body text that fills the preview window.\n".repeat(2000);
    let source = format!("#+TITLE: Top title\n#+date: 2026-09-28\n\n* About\n{body}");
    assert!(source.len() > 64 * 1024);
    let path = Path::new("x.org");
    let mut app = App::new(&source, path, 80, 22);
    assert!(plain_rows(&app)[0].starts_with("Title: Top title"));
    // A new window starts on the title row.
    assert_eq!(app.cursor, 0);
    assert!(app.source_point().is_some());
    app.set_point_row(0);
    let preview = app
        .prepare_viewport_preview(false, &Default::default(), None)
        .unwrap();
    assert_eq!(preview.source_start, 0);
    assert_eq!(preview.cursor, 0);
    assert!(pere_text::strip_ansi(&preview.lines[0]).starts_with("Title: Top title"));
    assert_eq!(preview.top_source_line(), Some(1));

    app.set_point_row(1);
    let preview = app
        .prepare_viewport_preview(false, &Default::default(), None)
        .unwrap();
    assert_eq!(preview.cursor, 1);
    assert!(pere_text::strip_ansi(&preview.lines[1]).contains("About"));

    app.set_point_row(0);
    app.viewport_preview = app.prepare_viewport_preview(true, &Default::default(), None);
    let chained = app
        .prepare_viewport_preview(true, &Default::default(), None)
        .unwrap();
    assert_eq!(chained.cursor, 0);
    assert!(pere_text::strip_ansi(&chained.lines[0]).starts_with("Title: Top title"));

    // `d` stages behind a preview; the stage lands with point on the title.
    app.viewport_preview = None;
    let mut nav = crate::tui::Navigation::new(app, None, false, path.to_owned());
    let document = nav.app.buffer.prepared_document().clone();
    let screen = crate::tui::ScreenSize {
        width: 80,
        height: 22,
    };
    crate::tui::visibility_dispatch::run_visibility_command(
        &mut nav,
        &document,
        None,
        crate::tui::keymap::Command::ToggleDrawers,
        screen,
        None,
    );
    assert!(nav.app.viewport_preview.is_some());
    let stage = nav.stage_rx.take().unwrap();
    nav.app.adopt_stage(stage.recv().unwrap());
    let app = nav.app;
    assert!(app.show_drawers);
    assert_eq!(app.cursor, 0);
    assert_eq!(app.top, 0);
    assert!(plain_rows(&app)[0].starts_with("Title: Top title"));
}

#[test]
fn title_row_keeps_marks_and_position() {
    let body = "Body line.\n".repeat(60);
    let source = format!("#+TITLE: Top title\n\n* About\n{body}");
    let mut app = App::new(&source, Path::new("x.org"), 80, 20);
    assert!(plain_rows(&app)[0].starts_with("Title: Top title"));
    app.set_point_row(0);
    assert!(app.position_indicator().starts_with("1/"));
    app.key(KeyEvent::new(KeyCode::Char('G'), KeyModifiers::SHIFT));
    assert!(app.cursor > 0);
    app.key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE));
    assert_eq!(app.cursor, 0);

    let mut late = App::new(LATE_TITLE_SOURCE, Path::new("x.org"), 80, 24);
    let intro = plain_rows(&late)
        .iter()
        .position(|row| row.contains("Intro paragraph"))
        .unwrap();
    for row in [0, intro] {
        let mark = late.mark_at(row, 0).unwrap();
        assert_eq!(late.row_for_mark(&mark), Some(row), "row {row}");
        late.cursor = row;
        assert!(late.position_indicator().starts_with("1/"));
    }
    late.set_point_row(intro);
    late.key(KeyEvent::new(KeyCode::Char('G'), KeyModifiers::SHIFT));
    late.key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE));
    assert_eq!(late.cursor, intro);
}

#[test]
fn long_org_title_draws_at_narrow_terminal_widths() {
    let source = format!(
        "#+TITLE: {}\n* Root decision\nBody.\n",
        "A proposed rendering architecture with a deliberately long title"
    );
    for width in [20, 54, 80] {
        let mut app = App::new(
            &source,
            Path::new("docs/adr-0001-render-system.org"),
            width,
            18,
        );
        assert!(app.rows()[0].contains("Title:"));
        app.draw(&mut Canvas::new(200, 60)).unwrap();
        app.top = 1;
        app.draw(&mut Canvas::new(200, 60)).unwrap();
    }
}

fn card_source(properties: &str) -> String {
    format!(
        "#+TITLE: Review\n* COMMENT meta\n:PROPERTIES:\n:CARD_ID: C776\n:TODO_STATE: STARTED\n{properties}:END:\n* Body\nParagraph [[file:x.org][x]].\n"
    )
}

#[test]
fn card_group_and_dependency_rows_link_each_card_id() {
    let source = card_source(":GROUPS: C779, C780\n:DEPENDS_ON: C778\n");
    for width in [100, 54] {
        let app = App::new(&source, Path::new("notes/C776/index.org"), width, 24);
        let rows = app.plain_rows();
        assert_eq!(rows[0], "Title: STARTED Review");
        assert_eq!(rows[1], "Groups: C779, C780");
        assert_eq!(rows[2], "Depends on: C778");
        assert_eq!(&app.view.source_lines[..3], &[None, None, None]);
        let hits = app.link_hits();
        let targets: Vec<_> = hits.iter().map(|hit| hit.target.as_str()).collect();
        assert_eq!(
            targets,
            [
                "file:../C779/index.org",
                "file:../C780/index.org",
                "file:../C778/index.org",
                "file:x.org"
            ]
        );
        assert_eq!((hits[0].row, hits[0].start, hits[0].end), (1, 8, 12));
        assert_eq!((hits[1].row, hits[1].start, hits[1].end), (1, 14, 18));
        assert_eq!(hits[2].row, 2);
        // The link under the pointer is the one whose columns it covers.
        let mouse = |column: u16, row: u16| crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::Moved,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        };
        let layout = app.frame_layout();
        let body = layout.body_input(crate::tui::window::MouseTarget::Window(layout.window));
        let at = |app: &App, column: u16, offset: u16| app.link_at_in(mouse(column, offset), body);
        let first_row = (0..30u16)
            .find(|row| at(&app, 9, *row).as_deref() == Some("file:../C779/index.org"))
            .expect("the first Groups link is hit-testable");
        assert_eq!(
            at(&app, 15, first_row).as_deref(),
            Some("file:../C780/index.org")
        );
        assert_eq!(at(&app, 13, first_row), None);
    }
}

#[test]
fn card_rows_show_odd_values_as_typed_and_wrap_at_narrow_widths() {
    // No card is read: an ID with no card file still shows and links, and
    // words that are not card IDs show as typed without links.
    let source = card_source(":GROUPS:  C999,,not-an-id C1/../x\n");
    let app = App::new(&source, Path::new("notes/C776/index.org"), 100, 24);
    assert_eq!(app.plain_rows()[1], "Groups: C999,,not-an-id C1/../x");
    let hits = app.link_hits();
    assert_eq!(hits[0].target, "file:../C999/index.org");
    assert_eq!(hits.iter().filter(|hit| hit.row == 1).count(), 1);
    let source = card_source(":GROUPS: C779 C780 C781\n:DEPENDS_ON: C778\n");
    for width in 8..30 {
        let app = App::new(&source, Path::new("notes/C776/index.org"), width, 24);
        let rows = app.plain_rows();
        let card_rows: Vec<_> = rows[1..]
            .iter()
            .take_while(|row| !row.contains("Body"))
            .collect();
        for row in &card_rows {
            assert!(crate::tui::label_width(row) <= width, "{width}: {row}");
        }
        // Every ID shows whole on some row, and each is a link.
        let text = card_rows
            .iter()
            .map(|row| row.trim())
            .collect::<Vec<_>>()
            .join(" ");
        for id in ["C779", "C780", "C781", "C778"] {
            assert!(text.contains(id), "{width}: {text}");
        }
        let targets: Vec<_> = app
            .link_hits()
            .into_iter()
            .filter(|hit| hit.row <= card_rows.len())
            .map(|hit| hit.target)
            .collect();
        assert_eq!(targets.len(), 4, "{width}: {targets:?}");
        for hit in app.link_hits() {
            assert!(hit.end <= width, "{width}");
        }
    }
}

#[test]
fn card_dependency_row_wraps_at_phone_width() {
    let source = card_source(":DEPENDS_ON: C890 C1010 C1012 C1013 C1014 C1018 C1019\n");
    let wide = App::new(&source, Path::new("notes/C1022/index.org"), 100, 24);
    assert_eq!(
        wide.plain_rows()[1],
        "Depends on: C890, C1010, C1012, C1013, C1014, C1018, C1019"
    );
    let app = App::new(&source, Path::new("notes/C1022/index.org"), 54, 24);
    let rows = app.plain_rows();
    assert_eq!(
        rows[1],
        "Depends on: C890, C1010, C1012, C1013, C1014, C1018,"
    );
    assert_eq!(rows[2], "            C1019");
    // Every ID is a link, the wrapped one included.
    let targets: Vec<_> = app
        .link_hits()
        .into_iter()
        .filter(|hit| hit.row == 1 || hit.row == 2)
        .map(|hit| hit.target)
        .collect();
    assert_eq!(targets.len(), 7, "{targets:?}");
    assert_eq!(targets[6], "file:../C1019/index.org");
}

#[test]
fn cards_without_group_properties_render_as_before() {
    let plain = card_source("");
    let app = App::new(&plain, Path::new("notes/C776/index.org"), 100, 24);
    let rows = app.plain_rows();
    assert_eq!(rows[0], "Title: STARTED Review");
    assert!(
        !rows
            .iter()
            .any(|row| row.contains("Groups:") || row.contains("Depends on:"))
    );
    assert_eq!(rows[1], "● Body");
    assert_eq!(app.link_hits().len(), 1);
    assert_eq!(app.view.source_lines[0], None);
    let ordinary = "#+TITLE: T\n* Body\n:PROPERTIES:\n:GROUPS: C1\n:END:\n";
    let app = App::new(ordinary, Path::new("x.org"), 100, 24);
    assert!(!app.plain_rows().iter().any(|row| row.contains("Groups:")));
}

#[test]
fn markdown_literal_titles_reach_tree_picker_header_and_reload_identity() {
    let raw = "Preamble λ\n\n# Use `$x$` \\$z$\n\nbody\n\n## Child `$a$`\n\nend\n";
    for width in [100, 54] {
        let mut app = App::new(raw, Path::new("n.md"), width, 24);
        let expected = "Use $x$ $z$";
        assert_eq!(app.outline[1].title(), expected);
        let items = crate::tui::buffer_outline_items(app.buffer.prepared_document(), false, true);
        assert_eq!(items[1].title(), expected);
        assert_eq!(
            app.search_candidates(crate::tui::SearchMode::Headings, r"\$x\$"),
            vec![1, 2]
        );
        let row = app
            .view
            .headings
            .iter()
            .find(|heading| heading.offset == app.outline[2].offset)
            .unwrap()
            .row;
        app.move_point(row as isize);
        app.top = row.saturating_sub(1);
        let breadcrumb = pere_text::strip_ansi(&app.breadcrumb(width).0);
        assert!(breadcrumb.contains(expected), "{breadcrumb}");
        app.start_outline_search();
        app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(app.search().is_none());
        app.enter_tree();
        let tree = app.tree_cache.as_ref().unwrap().lines.join("\n");
        assert!(pere_text::strip_ansi(&tree).contains(expected), "{tree}");
        let offset = app.outline[1].offset;
        let section = app
            .buffer
            .prepared_document()
            .section(offset..app.source.len());
        let items = crate::tui::buffer_outline_items(&section, false, false);
        assert_eq!(items[0].offset, 0);
        assert_eq!(items[0].title(), expected);
    }
}

/// Hovering a card ID echoes the card file it opens, as clicking it does,
/// and pointer motion over the same ID keeps that echo.
#[test]
fn hovering_a_card_id_echoes_its_card_file() {
    let source = card_source(":GROUPS: C779, C780\n");
    let mut app = App::new(&source, Path::new("notes/C776/index.org"), 100, 24);
    let layout = app.frame_layout();
    let body = layout.body_input(crate::tui::window::MouseTarget::Window(layout.window));
    let mouse = |column: u16, row: u16| crossterm::event::MouseEvent {
        kind: crossterm::event::MouseEventKind::Moved,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    };
    let row = (0..30u16)
        .find(|row| app.link_at_in(mouse(15, *row), body).is_some())
        .expect("the second Groups ID is under the pointer");
    assert!(app.update_hover_in(mouse(15, row), body));
    assert_eq!(app.echo_message.as_deref(), Some("file:../C780/index.org"));
    assert!(
        !app.update_hover_in(mouse(16, row), body),
        "same link, same echo"
    );
    assert!(app.update_hover_in(mouse(9, row), body));
    assert_eq!(app.echo_message.as_deref(), Some("file:../C779/index.org"));
}
