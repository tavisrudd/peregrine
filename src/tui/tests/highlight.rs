//! Current-line policy, highlight demand, prefetch and held frames.

use super::support::app;
use crate::folds::Folds;
use crate::tui::buffer::STYLE_HOLD_LIMIT as CODE_HOLD_LIMIT;
use crate::tui::tests::support as appearance;
use crate::tui::{App, Canvas};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::{
    path::Path,
    time::{Duration, Instant},
};

#[test]
fn current_line_survives_a_background_render_with_new_drawers_or_folds() {
    // A drawer or fold change on a large file lands as a new render
    // (`adopt_stage`); the current line is window state and stays drawn.
    let source = "* First\n:PROPERTIES:\n:ID: first\n:END:\nBody one.\n* Second\nBody two.\n";
    let path = Path::new("x.org");
    let highlighted = |app: &mut App| {
        let mut frame = Canvas::new(200, 60);
        app.draw(&mut frame).unwrap();
        appearance::has_background(&frame, crate::tui::faces::SELECTED_LINE.bg.unwrap())
    };
    let mut app = App::new(source, path, 80, 18);
    let document = app.buffer.prepared_document().clone();
    let runtime = app.buffer.runtime().clone();
    assert!(!highlighted(&mut app));
    // Not shown yet: a new render keeps it off until point moves.
    app.adopt_stage(App::with_literals(
        document.clone(),
        runtime.clone(),
        path,
        80,
        18,
        true,
        Default::default(),
    ));
    assert!(!highlighted(&mut app));

    app.set_point_row(app.cursor + 1);
    assert!(highlighted(&mut app));
    let line = app.view.source_lines[app.cursor];
    app.show_drawers = false;
    app.adopt_stage(App::with_literals(
        document.clone(),
        runtime.clone(),
        path,
        80,
        18,
        false,
        Default::default(),
    ));
    assert_eq!(app.view.source_lines[app.cursor], line);
    assert!(highlighted(&mut app), "hidden drawers");
    // The bounded stand-in drawn while the new render is not ready.
    app.viewport_preview = app.prepare_viewport_preview(true, &Default::default(), None);
    assert!(app.viewport_preview.is_some());
    assert!(highlighted(&mut app), "stand-in render");
    app.show_drawers = true;
    app.adopt_stage(App::with_literals(
        document.clone(),
        runtime.clone(),
        path,
        80,
        18,
        true,
        Default::default(),
    ));
    assert!(highlighted(&mut app), "shown drawers");
    let folded = Folds::from([0]);
    app.folded = folded.clone();
    app.adopt_stage(App::with_literals(
        document.clone(),
        runtime.clone(),
        path,
        80,
        18,
        true,
        folded,
    ));
    assert!(highlighted(&mut app), "folded");
}

#[test]
fn current_line_highlight_starts_after_navigation_and_stays_off_in_preview() {
    let mut app = App::new("* First\nBody.\n* Second\n", Path::new("x.org"), 80, 18);
    let mut frame = Canvas::new(200, 60);
    app.draw(&mut frame).unwrap();
    assert!(!appearance::has_background(
        &frame,
        crate::tui::faces::SELECTED_LINE.bg.unwrap()
    ));

    app.set_point_row(1);
    let mut frame = Canvas::new(200, 60);
    app.draw(&mut frame).unwrap();
    assert!(appearance::has_background(
        &frame,
        crate::tui::faces::SELECTED_LINE.bg.unwrap()
    ));

    app.picker_rows = Some(5);
    let mut frame = Canvas::new(200, 60);
    app.draw(&mut frame).unwrap();
    assert!(!appearance::has_background(
        &frame,
        crate::tui::faces::SELECTED_LINE.bg.unwrap()
    ));
}

/// Org, Markdown, `*log*` and `*help*` draw point's row through the one
/// highlight: the first content cell takes the line face, the row's
/// text is unchanged, and a search swaps in the document search face.
#[test]
fn every_document_buffer_draws_one_current_line() {
    use crate::tui::current_line::cell_background;
    let mut log = crate::tui::message_log::MessageLog::default();
    log.push("Opened a.org".to_owned());
    log.push("Opened b.org".to_owned());
    let help = crate::tui::help::help_source(
        &crate::tui::keymap::Keymap::document_defaults(crate::test_fixtures::catalog()),
        crate::mode::mode_for(Path::new("a.org")),
    );
    let buffers = [
        (
            "x.org",
            "* First\nBody one.\n* Second\nBody two.\n".to_owned(),
        ),
        ("x.md", "# First\n\nBody one.\n\n# Second\n".to_owned()),
        (
            crate::tui::message_log::LOG_PATH,
            log.org_source().text.into_owned(),
        ),
        (crate::mode::HELP_PATH, help.text.into_owned()),
    ];
    let (width, height) = (80, 18);
    for (path, source) in buffers {
        let mut app = App::new(&source, Path::new(path), width, height);
        let draw = |app: &mut App| {
            let mut frame = Canvas::new(width, height);
            app.draw(&mut frame).unwrap();
            frame
        };
        let y = |app: &App| {
            let layout = app.frame_layout();
            app.cursor - layout.content_top(app.top) + layout.rects.body.y
        };
        let frame = draw(&mut app);
        let row = y(&app);
        assert_eq!(cell_background(&frame, row, 0), None, "{path}");
        let before = frame.row_text(row + 1);
        app.set_point_row(app.cursor + 1);
        let frame = draw(&mut app);
        let row = y(&app);
        assert_eq!(frame.row_text(row), before, "{path}: text unchanged");
        assert_eq!(
            cell_background(&frame, row, 0),
            crate::tui::faces::SELECTED_LINE.bg
        );
        assert_eq!(cell_background(&frame, row, 1), None, "{path}");
        assert_eq!(cell_background(&frame, row, width - 2), None, "{path}");
        assert_eq!(cell_background(&frame, row, width - 1), None, "{path}");
        app.key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
        assert!(app.search().is_some(), "{path}");
        let frame = draw(&mut app);
        assert_eq!(
            cell_background(&frame, y(&app), 0),
            crate::tui::faces::SEARCH_SELECTED_RESULT.bg,
            "{path}: searching"
        );
        assert_eq!(
            cell_background(&frame, y(&app), width - 2),
            crate::tui::faces::SEARCH_SELECTED_RESULT.bg
        );
    }
}

/// A picker's `current_line` knob decides the line in its preview of a
/// document, on point where the view opened.
#[test]
fn a_document_preview_draws_the_line_when_the_picker_asks() {
    use crate::tui::buffer::{PickerPanel, PickerRows};
    use crate::tui::current_line::cell_background;
    for current_line in [false, true] {
        let mut app = App::new("* First\nBody.\n* Second\n", Path::new("x.org"), 80, 18);
        app.set_picker(Some(PickerRows {
            contents_only: true,
            rows: 5,
            current_line,
        }));
        let mut frame = Canvas::new(80, 18);
        app.draw(&mut frame).unwrap();
        let expected = current_line
            .then_some(crate::tui::faces::SELECTED_LINE.bg)
            .flatten();
        assert_eq!(
            cell_background(
                &frame,
                app.cursor - app.top + app.frame_layout().rects.body.y,
                0
            ),
            expected
        );
    }
}

#[test]
fn shifted_g_moves_to_last_tree_entry() {
    let mut app = app();
    app.enter_tree();
    app.tree_key(KeyEvent::new(KeyCode::Char('G'), KeyModifiers::SHIFT));
    let tree = app.tree_cache.as_ref().unwrap();
    assert_eq!(tree.cursor, tree.range_end - 1);
    let first = tree.range_start;
    app.tree_key(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE));
    assert_eq!(app.tree_cache.as_ref().unwrap().cursor, first);
}

#[test]
fn preview_uses_j_up_and_k_down() {
    let mut app = app();
    app.viewport_preview = app.prepare_viewport_preview(false, &Default::default(), Some(2));
    let start = app.viewport_preview.as_ref().unwrap().cursor;
    assert!(app.preview_key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE)));
    assert_eq!(app.viewport_preview.as_ref().unwrap().cursor, start + 1);
    assert!(app.preview_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE)));
    assert_eq!(app.viewport_preview.as_ref().unwrap().cursor, start);
}

#[test]
fn a_picker_preview_does_not_prefetch_offscreen_code_blocks() {
    use crate::tui::buffer::{self, PickerPanel};
    let source = "* Source\n#+begin_src rust\nfn main() {}\n#+end_src\n";
    let mut app = App::new(source, Path::new("x.org"), 80, 24);
    app.set_picker(Some(buffer::PickerRows {
        contents_only: true,
        rows: 10,
        current_line: false,
    }));
    assert!(!app.prefetch_code_row());
    assert!(app.highlighted_code.iter().all(Option::is_none));
    app.set_picker(None);
    assert!(app.prefetch_code_row());
}

#[test]
fn prefetch_discards_old_scroll_direction() {
    let mut source = String::from("* Source\n#+begin_src rust\n");
    for index in 0..80 {
        source.push_str(&format!("let value_{index} = {index};\n"));
    }
    source.push_str("#+end_src\n");
    let mut app = App::new(&source, Path::new("x.org"), 80, 12);
    assert!(app.prefetch_code_row());
    assert_eq!(app.prefetch_top, 0);
    app.top = 20;
    assert!(app.prefetch_code_row());
    assert_eq!(app.prefetch_direction, 1);
    assert_eq!(app.prefetch_cursor, 1);
    app.top = 10;
    assert!(app.prefetch_code_row());
    assert_eq!(app.prefetch_direction, -1);
    assert_eq!(app.prefetch_cursor, 1);
}

#[test]
fn a_frame_is_held_until_code_on_screen_is_highlighted() {
    // Blocks long enough that no worker can finish before the first ask.
    let mut source = String::from("* Babel\n#+begin_src rust\n");
    for index in 0..100 {
        source.push_str(&format!("let value_{index}: u32 = {index};\n"));
    }
    source.push_str("#+end_src\n#+begin_src python\n");
    for index in 0..100 {
        source.push_str(&format!("value_{index} = {index}  # note\n"));
    }
    source.push_str("#+end_src\n");
    let mut app = App::new(&source, Path::new("x.org"), 80, 24);
    let mut since = None;
    let hold = |app: &mut App, since: &mut Option<Instant>, now| {
        crate::tui::buffer::hold_for_styling(app, since, now)
    };
    let wait = |app: &mut App| {
        let deadline = Instant::now() + Duration::from_secs(5);
        while app.waiting_for_code_highlighting() && Instant::now() < deadline {
            app.poll_code_highlighting();
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    let now = Instant::now();
    assert!(hold(&mut app, &mut since, now), "a new view holds");
    assert!(app.highlighted_code[0].is_some(), "on screen: started");
    assert!(app.highlighted_code[1].is_none(), "off screen: not started");
    wait(&mut app);
    assert!(!hold(&mut app, &mut since, now));
    assert_eq!(since, None);
    // The frame drawn now has every code row on screen coloured.
    let expected = crate::render::render_view(&source, 79, true, &Default::default(), false);
    let expected: Vec<_> = expected.text.lines().collect();
    let block = app.view.code_blocks[0];
    let on_screen = app.viewport_height();
    for (row, line) in expected
        .iter()
        .enumerate()
        .take(on_screen)
        .skip(block.start_row)
    {
        assert_eq!(app.highlighted_code_line(row), Some(*line));
    }
    let mut frame = Canvas::new(app.width, app.height);
    app.draw(&mut frame).unwrap();
    assert!(
        frame
            .text_rows()
            .join("\n")
            .contains("let value_3: u32 = 3;")
    );

    // Scrolling to a block not yet highlighted holds too.
    app.top = app.view.code_blocks[1].start_row;
    let now = Instant::now();
    assert!(hold(&mut app, &mut since, now));
    assert!(app.highlighted_code[1].is_some());
    wait(&mut app);
    assert!(!hold(&mut app, &mut since, now));

    // A rebuilt layout holds again, at most CODE_HOLD_LIMIT from its
    // first held frame.
    app.reflow(70, 24);
    let now = Instant::now();
    assert!(hold(&mut app, &mut since, now));
    assert!(hold(&mut app, &mut since, now + CODE_HOLD_LIMIT / 2));
    assert!(!hold(&mut app, &mut since, now + CODE_HOLD_LIMIT));
    wait(&mut app);
    assert!(!hold(&mut app, &mut since, now + CODE_HOLD_LIMIT));
    assert_eq!(since, None);

    // So does a viewport preview, over its own rows.
    app.top = 0;
    app.viewport_preview = app.prepare_viewport_preview(false, &Default::default(), Some(2));
    assert!(hold(&mut app, &mut since, Instant::now()));
    let preview = app.viewport_preview.as_ref().unwrap();
    assert!(preview.highlighted_code[0].is_some());
    wait(&mut app);
    assert!(!hold(&mut app, &mut since, Instant::now()));

    // And a buffer the window left and shows again.
    app.viewport_preview = None;
    app.release_code_highlighting();
    assert!(hold(&mut app, &mut since, Instant::now()));
    wait(&mut app);
}

#[test]
fn a_source_frame_is_held_after_a_jump_until_its_rows_are_coloured() {
    use crate::tui::Overlay;
    use crossterm::event::{Event, KeyEvent, KeyModifiers};
    // Past the idle whole-file pass (512 KiB), so far rows are
    // highlighted only when a jump shows them. Emacs Lisp has no tree-sitter
    // colouring, so far rows wait for syntect's rows, long enough to observe
    // the hold; a tree-sitter window parse colours them within a millisecond.
    let contents = (1..=16_000)
        .map(|line| format!("fn item_{line}() -> usize {{ {line} }}\n"))
        .collect::<String>();
    let path = std::env::temp_dir().join(format!("pere-jump-hold-{}.el", std::process::id()));
    std::fs::write(&path, &contents).unwrap();
    let link = crate::tui::FileLink {
        path: path.clone(),
        revision: None,
        line: Some(1),
        search: None,
        column: None,
    };
    let mut nav = crate::tui::navigation::Navigation::new(
        App::new("* Origin\n", Path::new("origin.org"), 80, 24),
        None,
        false,
        path.clone(),
    );
    nav.install_initial_source(crate::tui::SourceView::open(&link, 80, 24).unwrap());
    let overlay = Overlay::None;
    let mut since = None;
    // Asks at `at` until the rows are coloured, so a slow debug build
    // never reaches the limit.
    let wait =
        |nav: &mut crate::tui::navigation::Navigation, since: &mut Option<Instant>, at: Instant| {
            let deadline = Instant::now() + Duration::from_secs(30);
            while crate::tui::frame_state::hold_window_frame(nav, &Overlay::None, since, at) {
                assert!(Instant::now() < deadline, "the rows were never coloured");
                std::thread::sleep(Duration::from_millis(1));
            }
        };
    wait(&mut nav, &mut since, Instant::now());
    assert_eq!(since, None);

    // A jump to the end, with no picker previewing the view: the frame
    // is held until the rows it shows are coloured, for at most the
    // limit.
    let view = nav.source_view.as_mut().unwrap();
    view.handle(Event::Key(KeyEvent::new(
        KeyCode::Char('G'),
        KeyModifiers::NONE,
    )));
    assert!(!view.previewing());
    assert!(!view.first_viewport_ready(), "the end is not coloured yet");
    let now = Instant::now();
    assert!(crate::tui::frame_state::hold_window_frame(
        &mut nav, &overlay, &mut since, now
    ));
    assert!(crate::tui::frame_state::hold_window_frame(
        &mut nav,
        &overlay,
        &mut since,
        now + CODE_HOLD_LIMIT / 2
    ));
    // The file info page covers the window: nothing to hold.
    let info = Overlay::FileInfo(crate::tui::file_info::FileInfo::open(
        path.clone(),
        None,
        &crate::mode::ORG_MODE,
    ));
    assert!(!crate::tui::frame_state::hold_window_frame(
        &mut nav, &info, &mut since, now
    ));
    wait(&mut nav, &mut since, now);
    assert_eq!(since, None);
    let view = nav.source_view.as_mut().unwrap();
    assert!(view.first_viewport_has_syntax_color());
    let mut frame = Canvas::new(80, 24);
    view.draw(&mut frame).unwrap();
    assert!(frame.text_rows().join("\n").contains("fn item_16000()"));

    // A search far away holds too, and a slow highlighter is waited
    // for at most the limit.
    view.go_to(8_000);
    let now = Instant::now();
    assert!(crate::tui::frame_state::hold_window_frame(
        &mut nav, &overlay, &mut since, now
    ));
    assert!(!crate::tui::frame_state::hold_window_frame(
        &mut nav,
        &overlay,
        &mut since,
        now + CODE_HOLD_LIMIT
    ));
    // Once coloured, the hold forgets when it started.
    wait(&mut nav, &mut since, now);
    assert!(!crate::tui::frame_state::hold_window_frame(
        &mut nav,
        &overlay,
        &mut since,
        now + CODE_HOLD_LIMIT
    ));
    assert_eq!(since, None);

    // A document shown in the window forgets the source view's hold.
    since = Some(now);
    nav.source_view = None;
    let _ =
        crate::tui::frame_state::hold_window_frame(&mut nav, &overlay, &mut since, Instant::now());
    assert_eq!(since, None);
    let _ = std::fs::remove_file(&path);
}

#[test]
fn source_blocks_highlight_only_when_requested_and_match_full_render() {
    let mut source = String::from("* Heading\n#+begin_src rust\n");
    for index in 0..200 {
        source.push_str(&format!(
            "let value_{index} = input.saturating_add({index}); // a long line that wraps near the viewport edge\n"
        ));
    }
    source.push_str("#+end_src\n* Later\n#+begin_src sh\nprintf '%s\\n' second\n#+end_src\n");
    let mut app = App::new(&source, Path::new("x.org"), 70, 24);
    assert_eq!(app.view.code_blocks.len(), 2);
    assert!(app.highlighted_code.iter().all(Option::is_none));

    let expected = crate::render::render_view(&source, 69, true, &Default::default(), false);
    let expected: Vec<_> = expected.text.lines().collect();
    let first = app.view.code_blocks[0];
    app.highlighted_code_line(first.start_row + 1);
    let deadline = Instant::now() + Duration::from_secs(5);
    while app.waiting_for_code_highlighting() && Instant::now() < deadline {
        app.poll_code_highlighting();
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(!app.waiting_for_code_highlighting());
    for (row, line) in expected
        .iter()
        .enumerate()
        .take(first.end_row)
        .skip(first.start_row)
    {
        assert_eq!(app.highlighted_code_line(row), Some(*line));
    }
    assert!(app.highlighted_code[0].is_some());
    assert!(app.highlighted_code[1].is_none());

    let second = app.view.code_blocks[1];
    app.highlighted_code_line(second.start_row + 1);
    let deadline = Instant::now() + Duration::from_secs(5);
    while app.waiting_for_code_highlighting() && Instant::now() < deadline {
        app.poll_code_highlighting();
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(!app.waiting_for_code_highlighting());
    for (row, line) in expected
        .iter()
        .enumerate()
        .take(second.end_row)
        .skip(second.start_row)
    {
        assert_eq!(app.highlighted_code_line(row), Some(*line));
    }

    let mut preview = app
        .prepare_viewport_preview(false, &Default::default(), Some(2))
        .unwrap();
    assert_eq!(preview.code_blocks.len(), 2);
    assert!(preview.highlighted_code.iter().all(Option::is_none));
    preview.highlighted_code_line(&source, preview.code_blocks[0].start_row + 1);
    let deadline = Instant::now() + Duration::from_secs(5);
    while preview.waiting_for_code_highlighting() && Instant::now() < deadline {
        preview.poll_code_highlighting();
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(!preview.waiting_for_code_highlighting());
    for (row, line) in expected
        .iter()
        .enumerate()
        .skip(preview.code_blocks[0].start_row)
        .take(5)
    {
        assert_eq!(preview.highlighted_code_line(&source, row), Some(*line));
    }
    assert!(preview.highlighted_code[1].is_none());

    let deep_row = app
        .view
        .source_lines
        .iter()
        .position(|line| *line == Some(190))
        .unwrap();
    app.top = deep_row;
    app.set_point_row(deep_row);
    let mut deep_preview = app
        .prepare_viewport_preview(false, &Default::default(), Some(190))
        .unwrap();
    assert_eq!(deep_preview.source_start, 0);
    let local_row = deep_preview
        .source_lines
        .iter()
        .position(|line| *line == Some(190))
        .unwrap();
    deep_preview.highlighted_code_line(&source, local_row);
    let deadline = Instant::now() + Duration::from_secs(5);
    while deep_preview.waiting_for_code_highlighting() && Instant::now() < deadline {
        deep_preview.poll_code_highlighting();
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(
        deep_preview.highlighted_code_line(&source, local_row),
        Some(expected[deep_row])
    );
}
