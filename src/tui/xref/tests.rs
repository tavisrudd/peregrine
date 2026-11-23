use super::*;
use crate::document::mode::ORG_MODE;
use crate::document::prepared_text::Projection;
use crate::tui::{ScreenSize, window::PanelRequest};
use crossterm::event::{KeyCode, KeyModifiers};
use pere_lang::modes::{EMACS_LISP_MODE, RUST_MODE};
use std::time::{Duration, Instant};

#[test]
fn infer_at_column_and_from_call() {
    assert_eq!(
        identifier_at(&RUST_MODE, "let value = make_item();", 19),
        Some("make_item")
    );
    assert_eq!(
        inferred_identifier(&RUST_MODE, "let value = make_item();", None),
        "make_item"
    );
    assert_eq!(
        inferred_identifier(&RUST_MODE, "pub struct Widget {", None),
        "Widget"
    );
    // A Lisp symbol keeps its hyphens; a Rust identifier stops at them.
    assert_eq!(
        identifier_at(&EMACS_LISP_MODE, "(pere-open-file name)", 5),
        Some("pere-open-file")
    );
    assert_eq!(identifier_at(&RUST_MODE, "a-b", 1), Some("a"));
}

#[test]
fn named_endpoints_select_xref_results_without_editing_the_query() {
    use super::super::keymap::{Command, Keymap, Mode, Resolution};
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
    let mut picker = XrefPicker {
        root: PathBuf::from("/repo"),
        origin: PathBuf::from("/repo/caller.rs"),
        resolved: true,
        request: Request::Symbols {
            catalog: crate::test_fixtures::catalog(),
            mode: &RUST_MODE,
            search: Search::Definitions,
            origin_line: 1,
            source: None,
            point: None,
        },
        options: MenuOptions {
            prompt: "Definition:",
            empty_result: "No definition found for",
            empty_result_uses_query: true,
            editable: true,
            preview: true,
            auto_jump: true,
        },
        query: "make_item".into(),
        cursor: 4,
        dirty: false,
        results: (0..3)
            .map(|line| Choice {
                location: Location {
                    path: PathBuf::from(format!("/repo/file{line}.rs")),
                    line: line + 1,
                    column: None,
                    snippet: format!("fn make_item_{line}() {{}}"),
                },
                position: None,
            })
            .collect(),
        mentions: false,
        selected: 1,
        echo: None,
        job: None,
        origin_key: (PathBuf::from("/repo/a.rs"), None),
        locations: HashMap::new(),
        preview: Preview::new(PreviewOptions::XREF, (PathBuf::from("/repo/a.rs"), None)),
    };
    let query = picker.query.clone();
    let cursor = picker.cursor;
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    map.set_modes(&RUST_MODE, &[Mode::Minibuffer, Mode::Xref]);
    let mut press_endpoint = |code, command| {
        assert_eq!(
            map.feed(KeyEvent::new(code, KeyModifiers::NONE)),
            Resolution::Command(command)
        );
        let key = KeyEvent::new(code, KeyModifiers::NONE);
        picker.handle(Event::Key(key), picker_layout(&picker, 24));
        picker.selected
    };
    assert_eq!(press_endpoint(KeyCode::Home, Command::SelectionStart), 0);
    assert_eq!(press_endpoint(KeyCode::End, Command::SelectionEnd), 2);
    assert_eq!(picker.query, query);
    assert_eq!(picker.cursor, cursor);
}

#[test]
fn resolved_commands_own_xref_editing_and_cancellation() {
    use crate::tui::keymap::Command;
    use crossterm::event::{Event, KeyEvent};
    let mut picker = test_picker("needle");
    let key = |code| Event::Key(KeyEvent::new(code, KeyModifiers::NONE));
    let layout = picker_layout(&picker, 24);
    assert!(matches!(
        picker.handle_command(key(KeyCode::Esc), None, layout),
        super::Action::Keep
    ));
    assert!(matches!(
        picker.handle_command(key(KeyCode::Enter), Some(Command::InputStart), layout),
        super::Action::Keep
    ));
    assert_eq!(picker.cursor, 0);
    assert_eq!(picker.query, "needle");
    assert!(matches!(
        picker.handle_command(key(KeyCode::Char('!')), Some(Command::MenuCancel), layout),
        super::Action::Cancel
    ));
}

fn test_picker(query: &str) -> XrefPicker {
    XrefPicker {
        root: PathBuf::from("/repo"),
        origin: PathBuf::from("/repo/a.rs"),
        resolved: true,
        request: Request::Symbols {
            catalog: crate::test_fixtures::catalog(),
            mode: &RUST_MODE,
            search: Search::Definitions,
            origin_line: 1,
            source: None,
            point: None,
        },
        options: MenuOptions {
            prompt: "Definition:",
            empty_result: "No definition found for",
            empty_result_uses_query: true,
            editable: true,
            preview: true,
            auto_jump: true,
        },
        query: query.to_owned(),
        cursor: query.len(),
        dirty: false,
        results: Vec::new(),
        mentions: false,
        selected: 0,
        echo: None,
        job: None,
        origin_key: (PathBuf::from("/repo/a.rs"), None),
        locations: HashMap::new(),
        preview: Preview::new(PreviewOptions::XREF, (PathBuf::from("/repo/a.rs"), None)),
    }
}

fn choice(path: &str, line: usize, snippet: impl Into<String>) -> Choice {
    Choice {
        location: Location {
            path: PathBuf::from(path),
            line,
            column: None,
            snippet: snippet.into(),
        },
        position: None,
    }
}

fn picker_layout(picker: &XrefPicker, height: usize) -> FrameLayout {
    FrameLayout::single(
        ScreenSize { width: 80, height },
        PanelRequest {
            active: true,
            rows: picker.rows(height),
        },
        1,
    )
}

#[test]
fn the_project_root_is_resolved_on_the_search_worker() {
    let root = std::env::temp_dir().join(format!("pere-xref-root-{}", std::process::id()));
    std::fs::create_dir_all(root.join(".git")).unwrap();
    std::fs::create_dir_all(root.join("src")).unwrap();
    let origin = root.join("src/lib.rs");
    std::fs::write(&origin, "fn main() {}\n").unwrap();
    let mut picker = test_picker("nothing_defines_this");
    picker.origin = origin.clone();
    picker.root = root.join("src");
    picker.resolved = false;
    picker.submit();
    let started = Instant::now();
    while !picker.poll() {
        assert!(started.elapsed() < SEARCH_DEADLINE, "search did not finish");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(picker.resolved);
    assert_eq!(picker.root, root.canonicalize().unwrap());
    assert_eq!(picker.origin, origin.canonicalize().unwrap());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_finished_search_shows_the_picker_only_for_a_choice() {
    let location = |line| choice("/repo/a.rs", line, String::new());
    let mut picker = test_picker("item");
    picker.results = vec![location(3)];
    assert_eq!(picker.settled(), Settled::Jump(location(3)));
    picker.results.push(location(9));
    assert_eq!(picker.settled(), Settled::Choose);
    picker.results.clear();
    picker.echo = Some("No definition found for item".into());
    assert_eq!(
        picker.settled(),
        Settled::Message(Some("No definition found for item".into()))
    );
}

#[test]
fn one_backlink_uses_the_shared_read_only_chooser_with_its_prepared_point() {
    let source = "* Heading\n<<goal>>\n[[goal][back to goal]]\n";
    let path = PathBuf::from("/repo/links.org");
    let document = OutlineDocument::from_source(&ORG_MODE, source, &path);
    let start = source.find("<<goal>>").unwrap() + 2;
    let anchor = start..start + "goal".len();
    let origin_key = (path.clone(), None);
    let mut picker =
        XrefPicker::for_backlinks(document.clone(), anchor, origin_key.clone(), path.clone());
    let started = Instant::now();
    while !picker.poll() {
        assert!(
            started.elapsed() < SEARCH_DEADLINE,
            "backlink lookup did not finish"
        );
        std::thread::yield_now();
    }

    assert_eq!(picker.results.len(), 1);
    assert_eq!(picker.settled(), Settled::Choose);
    assert_eq!(picker.origin_key(), &origin_key);
    assert!(
        picker.target(0).is_none(),
        "backlinks do not preview selections"
    );
    let choice = picker.results[0].clone();
    let position = choice.position.as_ref().expect("prepared acceptance point");
    assert_eq!(position.revision(), &document.revision());
    assert_eq!(choice.location.path, path);
    assert_eq!(choice.location.line, 3);
    assert_eq!(choice.location.column, Some(3));
    assert_eq!(choice.location.snippet, "[[goal][back to goal]]");

    let layout = picker_layout(&picker, 24);
    let mut canvas = Canvas::new(80, 24);
    picker.draw(&mut canvas, layout).unwrap();
    let prompt = pere_text::strip_ansi(&canvas.row_text(layout.frame_panel().prompt.y));
    assert!(prompt.contains("Backlinks:"));
    assert!(!prompt.contains("Definition:"));
    assert!(matches!(
        picker.handle(
            Event::Key(crossterm::event::KeyEvent::new(
                KeyCode::Char('x'),
                KeyModifiers::NONE,
            )),
            layout,
        ),
        Action::Keep
    ));
    assert!(picker.query.is_empty());
    assert!(!picker.dirty);
    assert!(matches!(
        picker.handle(
            Event::Key(crossterm::event::KeyEvent::new(
                KeyCode::Enter,
                KeyModifiers::NONE,
            )),
            layout,
        ),
        Action::Open(Choice {
            position: Some(_),
            ..
        })
    ));
}

#[test]
fn generated_backlinks_keep_the_prepared_choice_without_a_physical_origin() {
    let source = "* Generated\n<<goal>>\n[[goal][return here]]\n";
    let path = PathBuf::from("*generated*");
    let document = OutlineDocument::from_projection(
        &ORG_MODE,
        Projection::generated(source.to_owned(), Vec::new()),
    )
    .unwrap();
    let start = source.find("<<goal>>").unwrap() + 2;
    let anchor = start..start + "goal".len();
    let origin_key = (path.clone(), None);
    let mut picker =
        XrefPicker::for_backlinks(document.clone(), anchor, origin_key.clone(), path.clone());
    let started = Instant::now();
    while !picker.poll() {
        assert!(
            started.elapsed() < SEARCH_DEADLINE,
            "generated backlink lookup did not finish"
        );
        std::thread::yield_now();
    }

    assert_eq!(picker.origin_key(), &origin_key);
    assert_eq!(picker.results.len(), 1);
    assert_eq!(picker.settled(), Settled::Choose);
    let choice = &picker.results[0];
    let position = choice.position.as_ref().expect("prepared acceptance point");
    assert_eq!(position.revision(), &document.revision());
    assert!(position.origin().is_none());
    assert_eq!(choice.location.path, path);
    assert_eq!(choice.location.line, 3);
    assert_eq!(choice.location.column, Some(3));
    assert_eq!(choice.location.snippet, "[[goal][return here]]");
}

#[test]
fn empty_backlinks_return_a_message_without_preview_or_jump() {
    let source = "* Heading\n<<goal>>\nno links here\n";
    let path = PathBuf::from("/repo/empty.org");
    let document = OutlineDocument::from_source(&ORG_MODE, source, &path);
    let start = source.find("<<goal>>").unwrap() + 2;
    let mut picker = XrefPicker::for_backlinks(
        document,
        start..start + "goal".len(),
        (path.clone(), None),
        path,
    );
    let started = Instant::now();
    while !picker.poll() {
        assert!(
            started.elapsed() < SEARCH_DEADLINE,
            "backlink lookup did not finish"
        );
        std::thread::yield_now();
    }
    assert_eq!(
        picker.settled(),
        Settled::Message(Some("No backlinks found".into()))
    );
    assert!(picker.unique_result().is_none());
}

#[test]
fn xref_draws_into_the_resolved_frame_candidate_rect() {
    for (height, expected_rows) in [(4, 0), (6, 1), (30, 10)] {
        let mut picker = test_picker("symbol");
        picker.results = (0..12)
            .map(|index| {
                choice(
                    "/repo/definitions.rs",
                    index + 1,
                    format!("fn symbol_{index}() {{}}"),
                )
            })
            .collect();
        let layout = picker_layout(&picker, height);
        let panel = layout.frame_panel();
        assert_eq!(panel.candidates.height, expected_rows);
        if panel.candidates.height > 0 {
            assert!(panel.candidates.y + panel.candidates.height <= layout.echo.y);
        }
        if height == 30 {
            // The old viewport-derived row was 20; the frame's reserved
            // prompt and echo place this candidate panel at row 19.
            assert_eq!(panel.candidates.y, 19);
        }

        let mut canvas = Canvas::new(80, height);
        picker.draw(&mut canvas, layout).unwrap();
        for row in 0..expected_rows {
            assert!(
                pere_text::strip_ansi(&canvas.row_text(panel.candidates.y + row))
                    .contains(&format!("symbol_{row}")),
                "candidate row {row} was not drawn in the resolved panel at height {height}"
            );
        }
    }
}

#[test]
fn the_prompt_takes_the_shared_minibuffer_editing_keys() {
    let key = |code, modifiers| Event::Key(crossterm::event::KeyEvent::new(code, modifiers));
    let mut picker = test_picker("make_item value");
    picker.handle(
        key(KeyCode::Char('a'), KeyModifiers::CONTROL),
        picker_layout(&picker, 30),
    );
    assert_eq!(picker.cursor, 0);
    picker.handle(
        key(KeyCode::Char('f'), KeyModifiers::ALT),
        picker_layout(&picker, 30),
    );
    assert_eq!(picker.cursor, "make_item".len());
    picker.handle(
        key(KeyCode::Char('k'), KeyModifiers::CONTROL),
        picker_layout(&picker, 30),
    );
    assert_eq!(picker.query, "make_item");
    assert!(picker.dirty);
    picker.handle(
        key(KeyCode::Char('w'), KeyModifiers::CONTROL),
        picker_layout(&picker, 30),
    );
    assert_eq!(picker.query, "");
    picker.handle(
        key(KeyCode::Char('x'), KeyModifiers::NONE),
        picker_layout(&picker, 30),
    );
    assert_eq!(picker.query, "x");
    picker.results = vec![
        choice("/repo/a.rs", 1, String::new()),
        choice("/repo/b.rs", 2, String::new()),
    ];
    picker.handle(
        key(KeyCode::Char('n'), KeyModifiers::CONTROL),
        picker_layout(&picker, 30),
    );
    assert_eq!(picker.selected, 1);
    picker.handle(
        key(KeyCode::Char('p'), KeyModifiers::CONTROL),
        picker_layout(&picker, 30),
    );
    assert_eq!(picker.selected, 0);
}

#[test]
fn results_page_wheel_and_click_like_every_picker() {
    let key = |code| Event::Key(crossterm::event::KeyEvent::new(code, KeyModifiers::NONE));
    let mouse = |kind, row| {
        Event::Mouse(crossterm::event::MouseEvent {
            kind,
            column: 2,
            row,
            modifiers: KeyModifiers::NONE,
        })
    };
    let mut picker = test_picker("item");
    picker.results = (1..=30)
        .map(|line| choice("/repo/a.rs", line, String::new()))
        .collect();
    let height = 30;
    let layout = picker_layout(&picker, height);
    let rows = layout.frame_panel().candidates.height;
    picker.handle(key(KeyCode::PageDown), layout);
    assert_eq!(picker.selected, rows.div_ceil(2));
    picker.handle(key(KeyCode::PageUp), layout);
    assert_eq!(picker.selected, 0);
    let panel = layout.frame_panel().candidates.y as u16;
    picker.handle(
        mouse(crossterm::event::MouseEventKind::ScrollDown, panel),
        layout,
    );
    assert_eq!(picker.selected, 1);
    picker.handle(
        mouse(
            crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
            panel + 2,
        ),
        layout,
    );
    assert_eq!(picker.selected, 2);
    // A click below the last result selects nothing, as in every picker.
    picker.results.truncate(3);
    picker.selected = 0;
    picker.handle(
        mouse(
            crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
            panel + 5,
        ),
        layout,
    );
    assert_eq!(picker.selected, 0);
}

#[test]
fn tiny_panel_input_uses_candidate_bounds_and_keeps_page_steps() {
    let mouse = |kind, row| {
        Event::Mouse(crossterm::event::MouseEvent {
            kind,
            column: 2,
            row,
            modifiers: KeyModifiers::NONE,
        })
    };
    let page = |code| Event::Key(crossterm::event::KeyEvent::new(code, KeyModifiers::NONE));

    for (height, candidate_rows) in [(4, 0), (6, 1)] {
        let mut picker = test_picker("item");
        picker.results = (0..3)
            .map(|line| choice("/repo/a.rs", line + 1, format!("item_{line}")))
            .collect();
        picker.selected = 0;
        let layout = picker_layout(&picker, height);
        let panel = layout.frame_panel();
        assert_eq!(panel.candidates.height, candidate_rows);

        for row in [panel.modeline.y, panel.prompt.y, layout.echo.y] {
            picker.handle(
                mouse(crossterm::event::MouseEventKind::ScrollDown, row as u16),
                layout,
            );
            picker.handle(
                mouse(
                    crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
                    row as u16,
                ),
                layout,
            );
            assert_eq!(picker.selected, 0, "non-candidate row selected a result");
        }

        if candidate_rows == 0 {
            picker.handle(
                mouse(
                    crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
                    panel.candidates.y as u16,
                ),
                layout,
            );
            assert_eq!(picker.selected, 0);
        } else {
            picker.handle(
                mouse(
                    crossterm::event::MouseEventKind::ScrollDown,
                    panel.candidates.y as u16,
                ),
                layout,
            );
            assert_eq!(picker.selected, 1);
        }

        picker.selected = 0;
        picker.handle(page(KeyCode::PageDown), layout);
        assert_eq!(picker.selected, 1);
        picker.handle(page(KeyCode::PageUp), layout);
        assert_eq!(picker.selected, 0);
    }
}

#[test]
fn warmed_xref_draw_retains_its_measured_allocation_count() {
    const FRAMES: usize = 32;
    let mut picker = test_picker("make_item");
    picker
        .results
        .push(choice("/repo/definition.rs", 12, "pub fn make_item() {}"));
    let layout = picker_layout(&picker, 30);
    let mut canvas = Canvas::new(80, 30);
    canvas.begin_frame(80, 30);
    picker.draw(&mut canvas, layout).unwrap();
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..FRAMES {
            canvas.begin_frame(80, 30);
            picker.draw(&mut canvas, layout).unwrap();
        }
    });
    assert_eq!(allocations, FRAMES as u64 * 7);
}
