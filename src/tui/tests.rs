//! The TUI root's unit tests, one child module per suite.

mod bench_harness;
mod chrome;
mod companion;
mod document_scan;
mod drawers;
mod echo;
mod editor;
mod element_cycle;
mod external;
mod fold_depth;
mod frame_focus;
mod header;
mod heading_search;
mod highlight;
mod initial_targets;
mod jump_landing;
mod layout;
mod link_activation;
mod link_hits;
mod link_pulse;
mod link_resolution;
mod marks;
mod meta_minus_quits;
mod modeline;
mod outline_motion;
mod overlay;
mod pacing;
mod point_origins;
mod pointer;
mod position_notice;
mod provider;
mod search;
mod stage_adoption;
mod staged_search;
mod support;
mod title;
mod tree_search;

use super::{first_visible_match, strip_ansi, App, Canvas, InitialTarget, JumpTarget, SearchMode};
use crate::tui::keymap::Command as ViewCommand;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use std::path::Path;
use support::plain_rows;

#[test]
fn mark_picker_promotes_selected_mark_without_reordering_others() {
    let source = "* First\nBody\n* Second\nBody\n* Third\nBody\n";
    let mut app = App::new(source, Path::new("a.org"), 80, 24);
    let first = app.current_mark().unwrap();
    app.next_heading();
    let second = app.current_mark().unwrap();
    app.next_heading();
    let third = app.current_mark().unwrap();
    app.buffer.marks = vec![first.clone(), second.clone(), third.clone()].into();
    let mut picker = super::mark_picker::MarkPicker::new(
        &test_nav(app, &super::GlobalMarkRing::default(), Path::new("a.org")),
        &crate::document::OutlineDocument::org(source),
        super::mark_picker::Ring::Global,
    );
    picker.wait_for_labels();
    assert_eq!(picker.matches, vec![2, 1, 0]);
    assert_eq!(picker.labels[1].line, "* Second");
    picker.query = "Second".to_owned();
    picker.refresh();
    assert_eq!(picker.matches, vec![1]);
    super::promote_mark(&mut picker.candidates, picker.matches[0]);
    assert_eq!(
        picker
            .candidates
            .iter()
            .map(|saved| saved.mark.clone())
            .collect::<Vec<_>>(),
        vec![first.clone(), third.clone(), second.clone()]
    );
    super::promote_mark(&mut picker.candidates, 2);
    assert_eq!(
        picker
            .candidates
            .iter()
            .map(|saved| saved.mark.clone())
            .collect::<Vec<_>>(),
        vec![first, third, second]
    );
}

#[test]
fn global_marks_mouse_ignores_prompt_and_selects_visible_row() {
    use super::window::{FrameLayout, PanelRequest};
    use super::ScreenSize;
    let source = "* First\nBody\n* Second\nBody\n";
    let path = Path::new("marks.org");
    let mut origin = App::new(source, path, 80, 24);
    let first = origin.current_mark().unwrap();
    origin.next_heading();
    let second = origin.current_mark().unwrap();
    origin.marks = vec![first, second].into();
    let mut picker = super::mark_picker::MarkPicker::new(
        &test_nav(origin, &super::GlobalMarkRing::default(), path),
        &crate::document::OutlineDocument::org(source),
        super::mark_picker::Ring::Global,
    );
    picker.wait_for_labels();
    let size = ScreenSize {
        width: 80,
        height: 24,
    };
    let layout = FrameLayout::single(
        size,
        PanelRequest {
            active: true,
            rows: picker.rows(size.height),
        },
        1,
    );
    let panel = layout.frame_panel();
    assert_eq!(panel.candidates.y, panel.prompt.y + 1);
    let rows = panel.candidates.height;
    assert!(!super::SearchSelection::mouse(
        &mut picker,
        MouseEventKind::Down(MouseButton::Left),
        panel.prompt.y,
        panel.candidates.y,
        rows,
    ));
    assert_eq!(picker.selected, 0);
    assert!(super::SearchSelection::mouse(
        &mut picker,
        MouseEventKind::Down(MouseButton::Left),
        panel.candidates.y + 1,
        panel.candidates.y,
        rows,
    ));
    assert_eq!(picker.selected, 1);
}

/// A window on `app` at `path`, with `ring` as its global mark ring.
fn test_nav(app: App, ring: &super::GlobalMarkRing, path: &Path) -> super::navigation::Navigation {
    let mut nav = super::navigation::Navigation::new(app, None, false, path.to_owned());
    nav.global_marks.earlier_files = ring.earlier_files.clone();
    nav
}

#[test]
fn mark_picker_omits_shared_filename_and_shortens_mixed_filenames() {
    let source = "* Target\n";
    let app = App::new(source, Path::new("same.org"), 80, 24);
    let saved = super::FileMark {
        path: Path::new("/tmp/very/long/project/notes/2026-09-26-long-name.org").to_owned(),
        revision: None,
        mark: app.current_mark().unwrap(),
    };
    let label = super::mark_picker::mark_label(
        &saved,
        source,
        &super::source_line_offsets(source),
        &crate::mode::ORG_MODE,
    );
    let (location, line, context) =
        super::mark_picker::mark_picker_row_label(&saved, &label, 28, true, true, 1);
    assert_eq!(location, "1");
    assert_eq!(line, "* Target");
    assert!(context.is_empty());
    let (location, line, _) =
        super::mark_picker::mark_picker_row_label(&saved, &label, 28, false, false, 0);
    assert!(location.ends_with(":1"));
    assert!(!location.contains("/tmp/very/long/"));
    assert_eq!(line, "* Target");
}

#[test]
fn mark_picker_shows_marked_body_line_and_searches_it() {
    let source = "* Parent\n** Child\nFirst body line\nSecond unique line\n";
    let path = std::env::temp_dir().join(format!("ov-mark-body-{}.org", std::process::id()));
    std::fs::write(&path, source).unwrap();
    let app = App::new(source, &path, 80, 24);
    let mark = app.mark_for_line(4, 0, 2).unwrap();
    app.buffer.marks.push(mark);
    let mut nav = super::navigation::Navigation::new(app, None, false, path.clone());
    let mut picker = super::mark_picker::MarkPicker::new(
        &nav,
        &crate::document::OutlineDocument::org(source),
        crate::tui::mark_picker::Ring::Global,
    );
    picker.wait_for_labels();
    assert_eq!(picker.labels[0].line, "Second unique line");
    assert_eq!(picker.labels[0].context, "Child");
    picker.query = "unique".to_owned();
    picker.refresh();
    assert_eq!(picker.matches, vec![0]);
    // The picker's own window was never shrunk for the panel, so its
    // result rows fall below a 24-row frame.
    let mut drawn = Canvas::new(80, 60);
    picker
        .draw(
            &mut drawn,
            super::ScreenSize {
                width: 80,
                height: 24,
            },
            super::window::FrameLayout::single(
                super::ScreenSize {
                    width: 80,
                    height: 24,
                },
                super::window::PanelRequest {
                    active: true,
                    rows: picker.rows(24),
                },
                1,
            ),
        )
        .unwrap();
    let screen = super::strip_ansi(&drawn.ansi());
    assert!(screen.contains("Second unique line"));
    assert!(screen.contains("· Child"));
    // The preview of the mark lands on its line, which it highlights.
    picker.show_selection(&mut nav, 24);
    picker.preview.settle(&mut nav);
    assert_eq!(nav.app.current_mark().unwrap().source_line, 4);
    let mut drawn = Canvas::new(80, 24);
    nav.app.draw(&mut drawn).unwrap();
    assert!(drawn.ansi().contains(super::faces::SELECTED_LINE.ansi));
    std::fs::remove_file(path).unwrap();
}

#[test]
fn mark_picker_resize_keeps_the_selected_mark_landed() {
    let source = format!(
        "* Root\n{}",
        (2..=80)
            .map(|line| format!("Line {line}\n\n"))
            .collect::<String>()
    );
    let path = std::env::temp_dir().join(format!("ov-mark-resize-{}.org", std::process::id()));
    std::fs::write(&path, &source).unwrap();
    let app = App::new(&source, &path, 100, 30);
    let mark = app.mark_for_line(40, 0, 0).unwrap();
    app.buffer.marks.push(mark);
    let document = crate::document::OutlineDocument::org(&source);
    let mut nav = super::navigation::Navigation::new(app, None, false, path.clone());
    let mut picker =
        super::mark_picker::MarkPicker::new(&nav, &document, crate::tui::mark_picker::Ring::Global);
    picker.wait_for_labels();
    picker.show_selection(&mut nav, 30);
    picker.preview.settle(&mut nav);
    assert_eq!(nav.app.current_mark().unwrap().source_line, 40);

    picker.preview.resize(&mut nav, 30, 10, picker.rows(10));
    picker.show_selection(&mut nav, 10);
    assert_eq!(nav.app.current_mark().unwrap().source_line, 40);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn mark_picker_title_label_uses_org_metadata_and_keeps_its_source_line() {
    let source = "#+title: Project *overview*\n\nBody\n";
    let app = App::new(source, Path::new("title.org"), 80, 24);
    let saved = super::FileMark {
        path: Path::new("title.org").to_owned(),
        revision: None,
        mark: app.mark_for_line(1, 0, 0).unwrap(),
    };
    let label = super::mark_picker::mark_label(
        &saved,
        source,
        &super::source_line_offsets(source),
        &crate::mode::ORG_MODE,
    );
    assert_eq!(label.line, "Project overview");
    assert_eq!(saved.mark.source_line, 1);
}

#[test]
fn mark_picker_uses_raw_markdown_line_instead_of_projected_heading() {
    let path = std::env::temp_dir().join(format!("ov-mark-{}.md", std::process::id()));
    let raw = "# Parent\n## Child\nBody under child\n";
    std::fs::write(&path, raw).unwrap();
    let document =
        crate::document::OutlineDocument::from_source(&crate::mode::MARKDOWN_MODE, raw, &path);
    let app = App::from_document(&document, &path, 80, 24);
    app.buffer.marks.push(app.mark_for_line(2, 0, 1).unwrap());
    let nav = super::navigation::Navigation::new(app, None, false, path.clone());
    let mut picker =
        super::mark_picker::MarkPicker::new(&nav, &document, crate::tui::mark_picker::Ring::Global);
    // The raw Markdown line is read off the UI thread.
    assert_eq!(picker.labels[0].line, "…");
    assert!(picker.label_job.is_some());
    picker.wait_for_labels();
    assert_eq!(picker.labels[0].line, "## Child");
    std::fs::remove_file(path).unwrap();
}

#[test]
fn shared_mark_ring_keeps_source_and_outline_marks() {
    let path = std::env::temp_dir().join(format!("ov-source-mark-{}.rs", std::process::id()));
    std::fs::write(&path, "fn first() {}\nfn second() {}\n").unwrap();
    let link = super::FileLink {
        path: path.clone(),
        revision: None,
        line: Some(2),
        search: None,
        column: None,
    };
    let mut source = super::SourceView::open(&link, 80, 24).unwrap();
    let mut ring = super::GlobalMarkRing::default();
    let outline = App::new("* Origin\n", Path::new("origin.org"), 80, 24);
    ring.leave_file(
        Path::new("origin.org"),
        None,
        Vec::new(),
        outline.current_mark(),
    );
    ring.source_landing(&source);
    assert_eq!(ring.earlier_files.len(), 2);
    let mut nav = super::navigation::Navigation::new(
        outline,
        None,
        false,
        std::path::PathBuf::from("origin.org"),
    );
    nav.global_marks = ring;
    let mut picker = super::mark_picker::MarkPicker::new(
        &nav,
        &crate::document::OutlineDocument::org(""),
        crate::tui::mark_picker::Ring::Global,
    );
    picker.wait_for_labels();
    assert_eq!(picker.matches, vec![1, 0]);
    picker.show_selection(&mut nav, 24);
    assert!(nav.source_view.is_none(), "shown only once highlighted");
    picker.preview.settle(&mut nav);
    let view = nav.source_view.as_ref().unwrap();
    assert!(view.mark().line == 2 && view.first_viewport_ready());
    // A query with no match drops the preview of the last selection.
    picker.query = "no-such-mark".to_owned();
    picker.refresh();
    picker.show_selection(&mut nav, 24);
    assert!(nav.source_view.is_none(), "the window's own buffer");
    assert_eq!(nav.app.path, Path::new("origin.org"));
    picker.preview.restore(&mut nav);
    let mut ring = std::mem::take(&mut nav.global_marks);
    ring.leave_source(&mut source, false);
    ring.discard_current_at(&path, None, source.mark());
    assert_eq!(ring.take().unwrap().path, Path::new("origin.org"));
    std::fs::remove_file(path).unwrap();
}

#[test]
fn commit_target_renders_git_show_and_draws_current_line() {
    use crate::test_fixtures::FixtureDir;
    use std::process::Command;
    let fixture = FixtureDir::new(&[("global-git-config", b"")]);
    let root = fixture.path().join("repo");
    let template = fixture.path().join("empty-template");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir(&template).unwrap();
    let global_config = fixture.path().join("global-git-config");
    let git = |args: &[&str]| {
        let mut command = Command::new("git");
        command
            .env("GIT_CONFIG_GLOBAL", &global_config)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .arg("-C")
            .arg(&root)
            .args(args);
        command
    };
    let mut init = git(&["init", "-q", "--initial-branch=main"]);
    init.arg(format!("--template={}", template.display()));
    assert!(init.status().unwrap().success());
    let large = (0..2_000)
        .map(|line| format!("record {line:04} {}\n", "x".repeat(64)))
        .collect::<String>();
    std::fs::write(root.join("example.txt"), large).unwrap();
    assert!(git(&["add", "example.txt"]).status().unwrap().success());
    assert!(git(&[
        "-c",
        "commit.gpgsign=false",
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.invalid",
        "commit",
        "-qm",
        "preview fixture"
    ])
    .status()
    .unwrap()
    .success());
    assert!(
        git(&["config", "--local", "core.attributesFile", "/dev/null"])
            .status()
            .unwrap()
            .success()
    );
    let output = git(&["rev-parse", "--short", "HEAD"]).output().unwrap();
    let sha = String::from_utf8(output.stdout).unwrap().trim().to_owned();
    let path = crate::mode::git_show_virtual_path(&root, &sha);
    let (plain, colored) = super::git_show_content(&path, 80).unwrap();
    assert!(String::from_utf8_lossy(&plain).contains("preview fixture"));
    assert!(String::from_utf8_lossy(&plain).contains("record 1999"));
    assert!(colored.iter().any(|line| line.contains("example.txt")));
    assert!(String::from_utf8_lossy(&plain).contains("1 file changed"));
    let delta_available = Command::new("delta")
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success());
    if delta_available {
        // The input file is plain text and git_show_content requests
        // --color=never; these escape codes can only come from delta.
        assert!(colored.iter().any(|line| line.contains("\x1b[")));
    } else {
        assert!(colored.iter().all(|line| !line.contains("\x1b[")));
    }
    let outline = crate::source_outline::parse(&crate::mode::GIT_SHOW_MODE, &plain);
    let labels: Vec<&str> = outline.iter().map(|symbol| symbol.label.as_str()).collect();
    assert_eq!(labels[0], "Summary: preview fixture");
    assert!(labels.contains(&"example.txt"), "{labels:?}");
    // The commit view draws point's row through the one current-line
    // highlight, over delta's colours.
    let link = super::FileLink {
        path: path.clone(),
        revision: None,
        line: None,
        search: None,
        column: None,
    };
    let mut view = super::source_view::SourceView::open(&link, 80, 24).unwrap();
    view.draw(&mut Canvas::new(80, 24)).unwrap();
    view.go_to(3);
    let mut frame = Canvas::new(80, 24);
    view.draw(&mut frame).unwrap();
    let line_rows: Vec<usize> = (1..23)
        .filter(|&y| {
            [0, 78].iter().all(|&x| {
                super::current_line::cell_background(&frame, y, x) == super::faces::SELECTED_LINE.bg
            })
        })
        .collect();
    assert_eq!(line_rows.len(), 1, "one current line: {line_rows:?}");
}

#[test]
fn mark_rows_use_org_and_markdown_render_colors() {
    for (name, source, line) in [
        ("sample.org", "* TODO Review\nText with =code=\n", 1),
        ("sample.md", "# Parent\n## Child\n", 2),
    ] {
        let source = super::mark_picker::MarkSource::new(
            crate::mode::mode_for(Path::new(name)),
            source.to_owned(),
            None,
        );
        let colored = super::mark_picker::colored_mark_line(&source, line, 80).unwrap();
        assert!(colored.contains("\x1b["), "{name} mark should be colored");
        assert!(
            colored.contains(if name.ends_with(".md") {
                "Child"
            } else {
                "Review"
            }),
            "{name} mark should contain its heading"
        );
    }
    for (name, source) in [
        (
            "sample.org",
            "#+begin_src rust\nfn colored() {}\n#+end_src\n",
        ),
        ("sample.md", "```rust\nfn colored() {}\n```\n"),
    ] {
        let source = super::mark_picker::MarkSource::new(
            crate::mode::mode_for(Path::new(name)),
            source.to_owned(),
            None,
        );
        let colored = super::mark_picker::colored_mark_line(&source, 2, 80).unwrap();
        assert!(
            colored.contains("colored"),
            "{name} code mark should render"
        );
        assert!(
            colored.contains("\x1b["),
            "{name} code mark should be colored"
        );
    }
}

#[test]
fn mark_picker_keys_match_modifiers_exactly() {
    use super::search_ui::selection_key_direction;
    let key = |code, modifiers| KeyEvent::new(code, modifiers);
    assert_eq!(
        selection_key_direction(key(KeyCode::Down, KeyModifiers::NONE)),
        Some(1)
    );
    assert_eq!(
        selection_key_direction(key(KeyCode::Up, KeyModifiers::ALT)),
        Some(-1)
    );
    assert_eq!(
        selection_key_direction(key(KeyCode::Down, KeyModifiers::SHIFT)),
        None
    );
    assert_eq!(
        selection_key_direction(key(KeyCode::Up, KeyModifiers::CONTROL)),
        None
    );
    assert_eq!(
        selection_key_direction(key(KeyCode::Char('n'), KeyModifiers::CONTROL)),
        Some(1)
    );
    assert_eq!(
        selection_key_direction(key(
            KeyCode::Char('n'),
            KeyModifiers::CONTROL | KeyModifiers::ALT
        )),
        None
    );
    let app = App::new("* A\n", Path::new("a.org"), 80, 24);
    let picker = super::mark_picker::MarkPicker::new(
        &test_nav(app, &super::GlobalMarkRing::default(), Path::new("a.org")),
        &crate::document::OutlineDocument::org("* A\n"),
        super::mark_picker::Ring::Global,
    );
    let half = super::half_page(picker.rows(24)) as isize;
    let step = |code, modifiers| {
        super::mark_picker::mark_picker_page_step(key(code, modifiers), &picker, 24)
    };
    assert_eq!(step(KeyCode::PageDown, KeyModifiers::NONE), Some(half));
    assert_eq!(step(KeyCode::PageUp, KeyModifiers::NONE), Some(-half));
    assert_eq!(step(KeyCode::PageDown, KeyModifiers::SHIFT), None);
    assert_eq!(step(KeyCode::PageUp, KeyModifiers::CONTROL), None);
    assert_eq!(step(KeyCode::Tab, KeyModifiers::NONE), Some(1));
    assert_eq!(step(KeyCode::BackTab, KeyModifiers::SHIFT), Some(-1));
}

#[test]
fn mark_labels_for_other_files_load_off_the_ui_thread() {
    let path = std::env::temp_dir().join(format!("ov-mark-label-{}.rs", std::process::id()));
    std::fs::write(&path, "fn first() {}\nfn second() {}\n").unwrap();
    let mut ring = super::GlobalMarkRing::default();
    ring.push(super::FileMark::source(
        &path,
        None,
        super::SourceMark {
            exact: None,
            line: 2,
            column: 1,
            screen_offset: 0,
        },
    ));
    let app = App::new("* Here\n", Path::new("here.org"), 80, 24);
    let mut picker = super::mark_picker::MarkPicker::new(
        &test_nav(app, &ring, Path::new("here.org")),
        &crate::document::OutlineDocument::org("* Here\n"),
        super::mark_picker::Ring::Global,
    );
    assert_eq!(picker.labels[0].line, "…");
    picker.wait_for_labels();
    assert_eq!(picker.labels[0].line, "fn second() {}");
    let key = (path.clone(), None);
    let colored = super::mark_picker::colored_mark_line(&picker.sources[&key], 2, 80).unwrap();
    assert!(colored.contains("\x1b["));
    assert_eq!(strip_ansi(&colored), "fn second() {}");
    std::fs::remove_file(path).unwrap();
}

#[test]
fn mark_rows_start_at_their_own_block_only() {
    // A closing fence is not an opener: the paragraph after it renders
    // as text, not as code.
    let markdown = "```\ncode\n```\nplain *emph* line\n";
    let source = super::mark_picker::MarkSource::new(
        crate::mode::mode_for(Path::new("s.md")),
        markdown.to_owned(),
        None,
    );
    assert_eq!(source.blocks, vec![(1, 3)]);
    let row = strip_ansi(&super::mark_picker::colored_mark_line(&source, 4, 80).unwrap());
    assert!(row.contains("plain emph line"), "{row:?}");
    // A longer fence holds a shorter one.
    let nested = "````\n```\ninside\n````\n";
    let source = super::mark_picker::MarkSource::new(
        crate::mode::mode_for(Path::new("s.md")),
        nested.to_owned(),
        None,
    );
    assert_eq!(source.blocks, vec![(1, 4)]);
    // Org block keywords match in any case.
    let org = "* H\n#+BEGIN_SRC rust\nfn colored() {}\n#+END_SRC\ntext after\n";
    let source = super::mark_picker::MarkSource::new(
        crate::mode::mode_for(Path::new("s.org")),
        org.to_owned(),
        None,
    );
    assert_eq!(source.blocks, vec![(2, 4)]);
    let row = super::mark_picker::colored_mark_line(&source, 3, 80).unwrap();
    assert!(strip_ansi(&row).contains("fn colored()"));
    let text = strip_ansi(&super::mark_picker::colored_mark_line(&source, 5, 80).unwrap());
    assert!(text.contains("text after"));
}

#[test]
fn release_and_modifier_events_are_dropped_before_dispatch() {
    use super::{ignored_input, KeyEventKind, KeyResolution, Keymap, ViewCommand};
    use crossterm::event::{Event, ModifierKeyCode};
    let press = |code, modifiers| Event::Key(KeyEvent::new(code, modifiers));
    let release = |code, modifiers| {
        Event::Key(KeyEvent::new_with_kind(
            code,
            modifiers,
            KeyEventKind::Release,
        ))
    };
    let ctrl = KeyModifiers::CONTROL;
    let bare_ctrl = KeyCode::Modifier(ModifierKeyCode::LeftControl);
    assert!(ignored_input(&release(
        KeyCode::Char('q'),
        KeyModifiers::NONE
    )));
    assert!(ignored_input(&press(bare_ctrl, ctrl)));
    assert!(!ignored_input(&press(
        KeyCode::Char('q'),
        KeyModifiers::NONE
    )));
    assert!(!ignored_input(&Event::Key(KeyEvent::new_with_kind(
        KeyCode::Down,
        KeyModifiers::NONE,
        KeyEventKind::Repeat,
    ))));

    // C-x, release everything, press Ctrl again, then C-f: the keymap sees
    // only the two chords and resolves the command.
    let mut keymap = Keymap::document_defaults();
    keymap.set_modes(&crate::mode::ORG_MODE, &[], &[]);
    let mut last = None;
    for event in [
        press(bare_ctrl, ctrl),
        press(KeyCode::Char('x'), ctrl),
        release(KeyCode::Char('x'), ctrl),
        release(bare_ctrl, KeyModifiers::NONE),
        press(bare_ctrl, ctrl),
        press(KeyCode::Char('f'), ctrl),
        release(KeyCode::Char('f'), ctrl),
    ] {
        if ignored_input(&event) {
            continue;
        }
        let Event::Key(key) = event else {
            unreachable!()
        };
        last = Some(keymap.feed(key));
    }
    assert!(matches!(
        last,
        Some(KeyResolution::Command(ViewCommand::OpenProjectFile))
    ));
}

#[test]
fn document_keys_match_modifiers_exactly() {
    let source = "* One\n:PROPERTIES:\n:ID: one\n:END:\nBody\n** Two\nMore\n";
    let mut app = App::new(source, Path::new("keys.org"), 80, 24);
    let ctrl = |ch| KeyEvent::new(KeyCode::Char(ch), KeyModifiers::CONTROL);
    let alt = |ch| KeyEvent::new(KeyCode::Char(ch), KeyModifiers::ALT);
    assert!(!app.key(ctrl('q')));
    assert!(!app.key(alt('q')));
    assert!(!app.key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::SHIFT)));
    app.key(ctrl('d'));
    app.key(alt('d'));
    assert!(!app.show_drawers);
    app.key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE));
    assert!(app.show_drawers);

    let two = plain_rows(&app)
        .iter()
        .position(|row| row.contains("Two"))
        .unwrap();
    app.set_point_row(two);
    app.key(ctrl('u'));
    app.key(KeyEvent::new(KeyCode::Down, KeyModifiers::SHIFT));
    assert_eq!(app.cursor, two);
    app.key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::NONE));
    assert!(app.cursor < two);
    assert!(app.key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE)));
}

#[test]
fn control_l_repaints_only_outside_a_minibuffer() {
    let control_l =
        crossterm::event::Event::Key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL));
    assert!(super::refreshes_screen(&control_l, false));
    // In the file picker C-l is the parent directory.
    assert!(!super::refreshes_screen(&control_l, true));
    let plain_l =
        crossterm::event::Event::Key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE));
    assert!(!super::refreshes_screen(&plain_l, false));
}

#[test]
fn zoom_widening_keys_leave_an_open_search_alone() {
    use super::{navigation::Navigation, widen_partial_zoom, zoom_source_section};
    let path = Path::new("t.org");
    let raw = "* Top\ntop text\n** Sub A\nsub text\n* Other\nother text\n";
    let document = crate::document::OutlineDocument::from_source(&crate::mode::ORG_MODE, raw, path);
    let target = InitialTarget::Jump(JumpTarget::Heading("Sub A".to_owned()));
    let section = zoom_source_section(&document, &target).unwrap();
    let start = section.as_ptr() as usize - document.as_ptr() as usize;
    let mut app = App::from_document(
        &document.section(start..start + section.len()),
        path,
        80,
        24,
    );
    app.source_byte_base = start;
    let mut nav = Navigation::new(app, None, true, path.to_owned());
    let key = |ch| KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE);

    // `/t` searches the zoomed section; `t` is text, not the tree.
    nav.app.key(key('/'));
    assert!(!widen_partial_zoom(&mut nav, &document, Some(&target), key('t'), 80, 24).unwrap());
    nav.app.key(key('t'));
    assert_eq!(nav.app.search().unwrap().query, "t");
    assert!(nav.partial_zoom);

    nav.app.cancel_search();
    assert!(widen_partial_zoom(&mut nav, &document, Some(&target), key('t'), 80, 24).unwrap());
    assert!(!nav.partial_zoom);
    assert!(nav.app.tree_only());
    assert!(nav.app.tree_cache.as_ref().unwrap().state.shown);
    assert_eq!(nav.app.source.len(), raw.len());
}

/// A `--zoom` view counts as narrowed: the narrowing toggle and `w`
/// widen it to the whole document.
#[test]
fn narrowing_toggle_widens_a_zoom_section() {
    use super::{navigation::Navigation, run_narrowing, zoom_source_section, ScreenSize};
    let path = Path::new("t.org");
    let raw = "* Top\ntop text\n** Sub A\nsub text\n* Other\nother text\n";
    let document = crate::document::OutlineDocument::from_source(&crate::mode::ORG_MODE, raw, path);
    let target = InitialTarget::Jump(JumpTarget::Heading("Sub A".to_owned()));
    let screen = ScreenSize {
        width: 80,
        height: 24,
    };
    for command in [ViewCommand::NarrowToSubtreeToggle, ViewCommand::Widen] {
        let section = zoom_source_section(&document, &target).unwrap();
        let start = section.as_ptr() as usize - document.as_ptr() as usize;
        let mut app = App::from_document(
            &document.section(start..start + section.len()),
            path,
            80,
            24,
        );
        app.source_byte_base = start;
        let mut nav = Navigation::new(app, None, true, path.to_owned());
        run_narrowing(&mut nav, &document, Some(&target), command, screen);
        assert!(!nav.partial_zoom, "{command:?}");
        assert_eq!(nav.app.source.len(), raw.len(), "{command:?}");
        assert_eq!(nav.app.narrowed_to, None, "{command:?}");
        assert!(nav.app.plain_rows().join("\n").contains("other text"));
    }
}

#[test]
fn a_theme_swap_restyles_the_shown_and_hidden_documents_on_the_next_frame() {
    use super::faces::{self, FaceAttributes, Theme};
    use super::{fit_active_view, ScreenSize};
    let screen = ScreenSize {
        width: 80,
        height: 24,
    };
    let default_heading = faces::ORG_LEVEL_1.ansi;
    let mut shown = App::new("* One\nBody\n", Path::new("shown.org"), 80, 24);
    let mut hidden = App::new("* Two\n", Path::new("hidden.org"), 80, 24);
    let mut stage_rx = None;
    assert!(!fit_active_view(screen, &mut shown, None, &mut stage_rx));
    assert!(shown.rows()[0].contains(default_heading));
    let rows_before = shown.view.text.clone();

    let alternative = Theme {
        name: "alternative".to_owned(),
        faces: vec![(
            faces::ORG_LEVEL_1,
            FaceAttributes {
                fg: Some(Some([1, 2, 3])),
                ..FaceAttributes::default()
            },
        )],
        ..Theme::default()
    };
    let generation = faces::activate(&[&alternative]);
    assert_ne!(shown.theme_generation, generation);
    // The next frame renders the shown view again: the cached rows
    // were styled with the old generation.
    assert!(fit_active_view(screen, &mut shown, None, &mut stage_rx));
    assert!(stage_rx.is_none(), "a same-size restyle renders in place");
    assert_eq!(shown.theme_generation, generation);
    assert_ne!(shown.view.text, rows_before);
    // The swapped face still colours the heading, in the new colour.
    let swapped = faces::ORG_LEVEL_1.ansi;
    assert_ne!(swapped, default_heading);
    assert!(swapped.contains("38;2;1;2;3"), "{swapped:?}");
    assert!(shown.rows()[0].contains(swapped), "{:?}", shown.rows()[0]);
    assert!(!shown.rows()[0].contains(default_heading));
    assert_eq!(
        strip_ansi(&shown.rows()[0]),
        crate::render::with_bullets("{1} One")
    );
    // An unchanged theme costs the frame nothing more.
    assert!(!fit_active_view(screen, &mut shown, None, &mut stage_rx));
    // A buried buffer restyles when it is fitted to a window again.
    super::buffer::Fit::fit(&mut hidden, 80, 24);
    assert!(hidden.rows()[0].contains(swapped));

    // Back to the default theme: its own generation, its own colours.
    assert_eq!(faces::activate(&[]), 0);
    assert!(fit_active_view(screen, &mut shown, None, &mut stage_rx));
    assert_eq!(shown.view.text, rows_before);
}

#[test]
fn companion_keyword_markers_follow_contents_and_uncached_search_labels() {
    use super::{
        fit_active_view, run_heading_display_command, Canvas, DocumentTreeLabels, ScreenSize,
        TreeEntries,
    };
    for width in [100, 54] {
        let source = (0..60)
            .map(|i| format!("* TODO Item {i}\nbody\n"))
            .collect::<String>();
        let app = App::new(&source, Path::new("markers.org"), width, 30);
        let mut nav = super::navigation::Navigation::new(
            app,
            None,
            false,
            Path::new("markers.org").to_owned(),
        );
        nav.app.enter_tree();
        let screen = ScreenSize { width, height: 30 };
        let mut stage = None;
        let mut frame = Canvas::new(width, 30);
        for prefix in ["☐ TODO", "☐", "TODO"] {
            run_heading_display_command(&mut nav, ViewCommand::OrgCycleKeywordMarkers);
            fit_active_view(screen, &mut nav.app, None, &mut stage);
            nav.app.draw(&mut frame).unwrap();
            let tree = nav.app.tree_cache.as_ref().unwrap();
            let text = strip_ansi(&tree.lines[0]);
            assert!(text.contains(&format!("{prefix} Item 0")), "{text}");
            if prefix == "☐" {
                assert!(!text.contains("TODO"));
            }
            let entries = DocumentTreeLabels {
                tree,
                source: &nav.app.source,
                literals: nav.app.literals.view(0..nav.app.source.len()),
                todo: nav.app.buffer.document.todo_keywords(),
                outline: &nav.app.outline,
                width: nav
                    .app
                    .frame_layout()
                    .companion
                    .map_or(width, |rect| rect.body.width),
                show_ids: false,
                keyword_markers: nav.app.paragraph_layout.headings().keyword_markers,
            };
            assert!(entries
                .search_text(59)
                .contains(&format!("{prefix} Item 59")));
            assert!(
                tree.lines[59].is_empty(),
                "search leaves offscreen rows uncached"
            );
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                for _ in 0..10 {
                    nav.app.draw(&mut frame).unwrap();
                }
            });
            assert_eq!(allocations, 0, "warm marker display allocated");
        }
    }
}

#[test]
fn companion_markers_preserve_file_defined_keyword_states() {
    use super::{fit_active_view, run_heading_display_command, ScreenSize};
    let source = "#+TODO: NEXT(n) | FIXED(f)\n* NEXT Pending\n* FIXED Finished\n";
    let path = Path::new("custom.org");
    let app = App::new(source, path, 100, 30);
    let mut nav = super::navigation::Navigation::new(app, None, false, path.to_owned());
    nav.app.enter_tree();
    let mut stage = None;
    let mut frame = super::Canvas::new(100, 30);
    for (pending, finished) in [
        ("☐ NEXT Pending", "☑ FIXED Finished"),
        ("☐ Pending", "☑ Finished"),
        ("NEXT Pending", "FIXED Finished"),
    ] {
        run_heading_display_command(&mut nav, ViewCommand::OrgCycleKeywordMarkers);
        fit_active_view(
            ScreenSize {
                width: 100,
                height: 30,
            },
            &mut nav.app,
            None,
            &mut stage,
        );
        nav.app.draw(&mut frame).unwrap();
        let tree = nav.app.tree_cache.as_ref().unwrap();
        assert!(strip_ansi(&tree.lines[1]).contains(pending));
        assert!(strip_ansi(&tree.lines[2]).contains(finished));
    }
}

#[test]
fn heading_display_commands_restyle_the_shown_and_hidden_documents() {
    use super::{fit_active_view, run_heading_display_command, ScreenSize};
    let screen = ScreenSize {
        width: 80,
        height: 24,
    };
    let path = Path::new("shown.org");
    let shown = App::new("* TODO One\nBody\n", path, 80, 24);
    let mut hidden = App::new("** DONE Two\n", Path::new("hidden.org"), 80, 24);
    let mut nav = super::navigation::Navigation::new(shown, None, false, path.to_owned());
    let mut stage_rx = None;
    assert!(!fit_active_view(screen, &mut nav.app, None, &mut stage_rx));
    assert_eq!(
        strip_ansi(&nav.app.rows()[0]),
        crate::render::with_bullets("{1} TODO One")
    );

    run_heading_display_command(&mut nav, ViewCommand::OrgToggleLevelNumbers);
    assert_eq!(nav.app.echo_message.as_deref(), Some("Level numbers on"));
    // The next frame renders the shown view again, in place.
    assert!(fit_active_view(screen, &mut nav.app, None, &mut stage_rx));
    assert!(stage_rx.is_none(), "a same-size restyle renders in place");
    assert_eq!(
        strip_ansi(&nav.app.rows()[0]),
        crate::render::with_bullets("{1}₁ TODO One")
    );
    assert!(!fit_active_view(screen, &mut nav.app, None, &mut stage_rx));

    for (shown, echo) in [
        ("{1}₁ ☐ TODO One", "Keyword markers: beside the keyword"),
        ("{1}₁ ☐ One", "Keyword markers: instead of the keyword"),
        ("{1}₁ TODO One", "Keyword markers: off"),
    ] {
        run_heading_display_command(&mut nav, ViewCommand::OrgCycleKeywordMarkers);
        assert_eq!(nav.app.echo_message.as_deref(), Some(echo));
        assert!(fit_active_view(screen, &mut nav.app, None, &mut stage_rx));
        assert_eq!(
            strip_ansi(&nav.app.rows()[0]),
            crate::render::with_bullets(shown)
        );
    }
    // A buried buffer restyles when it is fitted to a window again.
    assert_eq!(
        strip_ansi(&hidden.rows()[0]),
        crate::render::with_bullets("*{2} DONE Two")
    );
    super::buffer::Fit::fit(&mut hidden, 80, 24);
    assert_eq!(
        strip_ansi(&hidden.rows()[0]),
        crate::render::with_bullets("*{2}₂ DONE Two")
    );

    run_heading_display_command(&mut nav, ViewCommand::OrgToggleLevelNumbers);
    assert!(fit_active_view(screen, &mut nav.app, None, &mut stage_rx));
    assert_eq!(
        strip_ansi(&nav.app.rows()[0]),
        crate::render::with_bullets("{1} TODO One")
    );
}

#[test]
fn tree_ids_are_hidden_until_toggled_and_the_search_matches_shown_text() {
    use super::{fit_active_view, run_heading_display_command, ScreenSize, TreeSearch};
    let screen = ScreenSize {
        width: 80,
        height: 24,
    };
    let source = "* Root\n:PROPERTIES:\n:ID: org:root\n:END:\n** Child\n:PROPERTIES:\n:ID: org:child\n:END:\n";
    let path = Path::new("ids.org");
    let mut app = App::new(source, path, 80, 24);
    app.enter_tree();
    let shown = |app: &App| -> Vec<String> {
        app.tree_cache
            .as_ref()
            .unwrap()
            .lines
            .iter()
            .map(|line| strip_ansi(line))
            .collect()
    };
    assert!(shown(&app)[0].ends_with("Root"), "{:?}", shown(&app));
    assert!(shown(&app)[1].ends_with("Child"));
    let mut nav = super::navigation::Navigation::new(app, None, false, path.to_owned());
    let mut stage_rx = None;

    run_heading_display_command(&mut nav, ViewCommand::OutlineToggleIds);
    assert_eq!(nav.app.echo_message.as_deref(), Some("Tree IDs on"));
    assert!(fit_active_view(screen, &mut nav.app, None, &mut stage_rx));
    assert!(nav.app.tree_only(), "the tree stays open");
    let rows = shown(&nav.app);
    assert!(rows[0].ends_with("Root  [org:root]"), "{rows:?}");
    assert!(rows[1].ends_with("Child  [org:child]"), "{rows:?}");
    assert!(
        nav.app.tree_cache.as_ref().unwrap().lines[0].contains(crate::tui::faces::OUTLINE_ID.ansi),
        "IDs use the outline-id face"
    );

    run_heading_display_command(&mut nav, ViewCommand::OutlineToggleIds);
    assert_eq!(nav.app.echo_message.as_deref(), Some("Tree IDs off"));
    assert!(fit_active_view(screen, &mut nav.app, None, &mut stage_rx));
    assert!(shown(&nav.app).iter().all(|row| !row.contains("org:")));

    // The tree search matches the rows as drawn: hidden IDs are not
    // searched, shown ones are.
    let matches = |app: &mut App| {
        app.set_tree_search(Some(TreeSearch {
            input_cursor: 0,
            query: "org:child".to_owned(),
            matches: Vec::new(),
            selected: 0,
            origin_cursor: 0,
            origin_top: 0,
            direction: 1,
        }));
        app.refresh_tree_search();
        app.tree_search().unwrap().matches.clone()
    };
    assert!(matches(&mut nav.app).is_empty());
    run_heading_display_command(&mut nav, ViewCommand::OutlineToggleIds);
    assert!(fit_active_view(screen, &mut nav.app, None, &mut stage_rx));
    assert_eq!(matches(&mut nav.app), [1]);
}

#[test]
fn hidden_views_fit_the_screen_when_they_return() {
    use super::{fit_active_view, FileLink, ScreenSize, SourceView};
    let screen = ScreenSize {
        width: 100,
        height: 40,
    };
    // An Org view that missed resizes while a source view was on top.
    let mut app = App::new("* One\nBody\n", Path::new("fit.org"), 100, 30);
    let mut stage_rx = None;
    assert!(fit_active_view(screen, &mut app, None, &mut stage_rx));
    assert_eq!((app.width, app.height), (100, 40));
    assert!(stage_rx.is_some());
    assert!(!fit_active_view(screen, &mut app, None, &mut stage_rx));

    // A source view laid out before the resize is refitted, and the Org
    // view behind it is left alone until it returns.
    let path = std::env::temp_dir()
        .join(format!("ov-fit-screen-{}", std::process::id()))
        .with_extension("rs");
    std::fs::write(&path, "fn main() {}\n").unwrap();
    let link = FileLink {
        path: path.clone(),
        revision: None,
        line: None,
        search: None,
        column: None,
    };
    let mut view = SourceView::open(&link, 100, 30).unwrap();
    let mut behind = App::new("* One\n", Path::new("behind.org"), 100, 30);
    let mut stage_rx = None;
    assert!(fit_active_view(
        screen,
        &mut behind,
        Some(&mut view),
        &mut stage_rx
    ));
    assert_eq!(view.panel_geometry().0, 100);
    assert_eq!(view.panel_geometry().1, 40);
    assert_eq!(behind.height, 30);
    assert!(stage_rx.is_none());
    std::fs::remove_file(path).unwrap();
}

#[test]
fn every_confirmation_answer_has_its_log_event_and_echo() {
    use super::{confirmation_outcome, Answer, LinkEvent};
    let url = "https://example.com/x";
    assert_eq!(
        confirmation_outcome(url, Answer::Yes, Some(Ok(()))),
        (LinkEvent::Opened, format!("Opened {url}"))
    );
    let failed = std::io::Error::new(std::io::ErrorKind::NotFound, "no xdg-open");
    assert_eq!(
        confirmation_outcome(url, Answer::Yes, Some(Err(failed))),
        (
            LinkEvent::Failed("no xdg-open".to_owned()),
            "Browser open failed: no xdg-open".to_owned()
        )
    );
    assert_eq!(
        confirmation_outcome(url, Answer::No, None),
        (LinkEvent::Declined, "Browser link cancelled".to_owned())
    );
    assert_eq!(
        confirmation_outcome(url, Answer::TimedOut, None),
        (
            LinkEvent::TimedOut,
            "Browser link cancelled: no answer in 5 s".to_owned()
        )
    );
}

#[test]
fn folding_a_heading_far_above_the_viewport_waits_for_the_full_render() {
    let mut source = String::from("* Big\n");
    for line in 0..400 {
        source.push_str(&format!("Body line {line} {}\n", "x".repeat(200)));
    }
    source.push_str("* After\nTail\n");
    assert!(source.len() > 64 * 1024);
    let path = Path::new("big.org");
    let mut app = App::new(&source, path, 80, 24);
    let row_of = |app: &App, line| {
        app.view
            .source_lines
            .iter()
            .position(|candidate| *candidate == Some(line))
            .unwrap()
    };
    // A heading inside the backward scan still gets the quick preview.
    app.set_point_row(row_of(&app, 100));
    app.top = app.cursor - 5;
    let (show_drawers, folded, anchor) = app
        .viewport_change(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE))
        .unwrap();
    let preview = app
        .prepare_viewport_preview(show_drawers, &folded, anchor)
        .unwrap();
    assert!(strip_ansi(&preview.lines[preview.cursor]).contains("Big"));

    // Past the scan, no preview is rendered on the UI thread; the
    // background render shows the fold with the heading selected.
    app.set_point_row(row_of(&app, 300));
    app.top = app.cursor - 5;
    let (show_drawers, folded, anchor) = app
        .viewport_change(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(anchor, Some(1));
    assert!(app
        .prepare_viewport_preview(show_drawers, &folded, anchor)
        .is_none());
    app.select_line_for_stage(1);
    app.pending_view = Some((app.show_drawers, app.folded.clone()));
    app.show_drawers = show_drawers;
    app.folded = folded.clone();
    app.adopt_stage(App::new_with_view(
        &source,
        &crate::mode::ORG_MODE,
        path,
        80,
        24,
        show_drawers,
        folded,
    ));
    let rows = plain_rows(&app);
    assert!(rows[app.cursor].contains("Big"), "{:?}", rows[app.cursor]);
    assert!(!rows.iter().any(|row| row.contains("Body line 300")));
    assert!(rows.iter().any(|row| row.contains("After")));
}

#[test]
fn input_typed_while_the_first_file_opens_is_queued() {
    use super::{typeahead_input, TypeaheadInput};
    use crossterm::event::Event;
    let key = |ch| Event::Key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    for ch in ['/', 'r', 'e', 'a', 'd', 'm'] {
        assert_eq!(typeahead_input(&key(ch)), TypeaheadInput::Queue);
    }
    assert_eq!(typeahead_input(&key('q')), TypeaheadInput::Quit);
    assert_eq!(
        typeahead_input(&Event::Resize(54, 30)),
        TypeaheadInput::Resize(54, 30)
    );
    let mouse = |kind| {
        Event::Mouse(MouseEvent {
            kind,
            column: 1,
            row: 1,
            modifiers: KeyModifiers::NONE,
        })
    };
    assert_eq!(
        typeahead_input(&mouse(MouseEventKind::Down(MouseButton::Left))),
        TypeaheadInput::Queue
    );
    assert_eq!(
        typeahead_input(&mouse(MouseEventKind::Moved)),
        TypeaheadInput::Ignore
    );
    assert_eq!(typeahead_input(&Event::FocusGained), TypeaheadInput::Ignore);
}

#[test]
fn a_start_up_duplicate_id_shows_in_the_echo_area_and_the_message_log() {
    let path = Path::new("/srv/notes/a.org");
    let app = App::from_document(
        &crate::document::OutlineDocument::from_source(&crate::mode::ORG_MODE, "* One\n", path),
        path,
        80,
        24,
    );
    let mut nav = super::navigation::Navigation::new(app, None, false, path.to_owned());
    let mut messages = super::message_log::MessageLog::default();
    let duplicate = crate::paths::DuplicateId {
        summary: "Duplicate ID in 2 files; opened a.org".to_owned(),
        details: String::new(),
        id: "x".to_owned(),
        root: "/srv/notes".into(),
        chosen: path.to_owned(),
        others: vec!["/srv/notes/b.org".into()],
    };
    super::announce_duplicate_id(&mut nav, &mut messages, &duplicate);
    assert_eq!(
        nav.app.echo_message.as_deref(),
        Some("Duplicate ID in 2 files; opened a.org (M-x messages)")
    );
    assert!(messages
        .org_source()
        .contains("Duplicate Org ID \"x\" in 2 files"));
    // The event loop notes the echo text it shows; no INFO copy follows.
    messages.note_echo(
        nav.app.echo_message.as_deref().unwrap(),
        super::message_log::EchoKind::Logged,
    );
    assert_eq!(messages.entries().count(), 1);
}

/// `?`, `M-x describe-bindings` and `g l` switch the window to the
/// generated buffer in the one step, through the buffer switch every
/// open goes through: no picker or pending state stands between, and
/// `q` returns to the buffer they were used from.
#[test]
fn generated_buffers_open_directly_and_q_returns() {
    let messages = super::message_log::MessageLog::default();
    let keymap = super::keymap::Keymap::document_defaults();
    for (path, source) in [
        ("/srv/notes/a.org", "* One\nBody.\n"),
        ("/srv/notes/a.md", "# One\n\nBody.\n"),
    ] {
        let path = Path::new(path);
        let app = App::new(source, path, 80, 24);
        let mut nav = super::navigation::Navigation::new(app, None, false, path.to_owned());
        for command in [
            super::keymap::Command::Help,
            super::keymap::Command::ShowLog,
        ] {
            let generated = Path::new(super::generated_path(command));
            let defaults = std::sync::Arc::new(crate::resource::NavigationContext {
                directory: std::path::PathBuf::from("/session-launch"),
                project_root: None,
            });
            let session = super::session_data(&messages, &keymap, nav.major_mode(), &defaults);
            nav.open_generated(generated, &session, 80, 24);
            assert_eq!(nav.current_path, generated, "{path:?}");
            assert!(nav.shows_generated());
            let Some(visit) = nav.bury_buffer(80, 24) else {
                panic!("q has a buffer to return to");
            };
            assert!(matches!(visit, super::navigation::Visit::Shown));
            assert_eq!(nav.current_path, path);
        }
    }
}

#[test]
fn generated_help_links_land_in_the_same_snapshot_for_enter_and_pointer() {
    use super::{
        activate_document_link, run_org_enter, LinkActivation, MessageLog, Navigation, Overlay,
        ScreenSize,
    };
    let path = Path::new("/outside-launch/notes.org");
    let startup = crate::document::OutlineDocument::from_source(
        &crate::mode::ORG_MODE,
        "* Invoker\nBody\n",
        path,
    );
    let defaults = std::sync::Arc::new(crate::resource::NavigationContext {
        directory: std::path::PathBuf::from("/session-launch"),
        project_root: None,
    });
    let keymap = super::keymap::Keymap::document_defaults();
    for mode in [&crate::mode::ORG_MODE, &crate::mode::RUST_MODE] {
        for width in [100, 54] {
            let screen = ScreenSize { width, height: 30 };
            let mut messages = MessageLog::default();
            let mut session = super::session_data(&messages, &keymap, mode, &defaults);
            let contents = crate::mode::HELP_MODE
                .generator()
                .unwrap()
                .content(&session);
            let document =
                crate::document::OutlineDocument::from_generated(&crate::mode::HELP_MODE, contents)
                    .unwrap();
            let hits = App::from_document(&document, Path::new(crate::mode::HELP_PATH), width, 30)
                .link_hits();
            let local: Vec<_> = hits
                .into_iter()
                .filter(|hit| hit.target.starts_with('*'))
                .collect();
            assert!(!local.is_empty());
            for hit in local {
                for enter in [true, false] {
                    let app = App::from_document(&startup, path, width, 30);
                    let mut nav = Navigation::new(app, None, false, path.to_owned());
                    session = super::session_data(&messages, &keymap, mode, &defaults);
                    nav.open_generated(Path::new(crate::mode::HELP_PATH), &session, width, 30);
                    let revision = nav.app.buffer.document.revision();
                    let id = nav.selected_id;
                    nav.app.set_point_row(hit.row);
                    nav.app.point = nav.app.buffer.document.position(
                        hit.prepared_offset.unwrap(),
                        crate::document::Affinity::Before,
                    );
                    nav.app.top = hit.row;
                    let layout = nav.app.frame_layout();
                    let body = layout.body_input(super::window::MouseTarget::Window(layout.window));
                    let mouse = MouseEvent {
                        kind: MouseEventKind::Down(MouseButton::Left),
                        column: hit.start as u16,
                        row: super::HEADER_ROWS as u16,
                        modifiers: KeyModifiers::NONE,
                    };
                    let activation = nav.app.link_hit_at_in(mouse, body).unwrap();
                    assert_eq!(activation.target, hit.target);
                    let mut overlay = Overlay::None;
                    let expected = super::internal_link(
                        &document,
                        Path::new(crate::mode::HELP_PATH),
                        &hit.target,
                    )
                    .unwrap()
                    .unwrap();
                    let super::InternalLink::Here(super::InitialTarget::Jump(
                        super::JumpTarget::Line(line),
                    )) = expected
                    else {
                        panic!("local generated heading")
                    };
                    let job = if enter {
                        run_org_enter(&mut nav, &startup, &mut messages, &mut overlay, screen)
                    } else {
                        activate_document_link(
                            &mut nav,
                            &startup,
                            LinkActivation {
                                link: activation.target,
                                prepared_offset: activation.prepared_offset,
                                external: false,
                                pointer: Some((mouse, body)),
                            },
                            &mut messages,
                            &mut overlay,
                            screen,
                        )
                    };
                    assert!(job.is_none());
                    assert_eq!(nav.app.current_mark().unwrap().source_line, line);
                    assert_eq!(nav.app.buffer.document.revision(), revision);
                    assert_eq!(nav.selected_id, id);
                    assert_eq!(
                        nav.filesystem_navigation_context().unwrap().directory,
                        defaults.directory
                    );
                    assert!(nav
                        .app
                        .buffer
                        .document
                        .origins()
                        .resolve(hit.prepared_offset.unwrap())
                        .is_none());
                    assert!(matches!(
                        nav.bury_buffer(width, 30),
                        Some(super::navigation::Visit::Shown)
                    ));
                    assert_eq!(nav.current_path, path);
                }
            }
        }
    }
}

#[test]
fn generated_navigation_does_not_grant_relative_link_authority() {
    let document = crate::document::OutlineDocument::from_generated(
        &crate::mode::ORG_MODE,
        crate::mode::GeneratedContent {
            projection: crate::document::Projection::plain(std::borrow::Cow::Borrowed(
                "* Here\n[[file:relative.org][relative]] [[id:absent][absent]]\n",
            )),
            navigation: Some(std::sync::Arc::new(crate::resource::NavigationContext {
                directory: std::path::PathBuf::from("/session-launch"),
                project_root: None,
            })),
        },
    )
    .unwrap();
    let app = App::from_document(&document, Path::new(crate::mode::HELP_PATH), 100, 30);
    let hits = app.link_hits();
    let mut nav = super::navigation::Navigation::new(
        app,
        None,
        false,
        std::path::PathBuf::from(crate::mode::HELP_PATH),
    );
    for hit in hits {
        let before = nav.app.current_mark();
        assert!(super::activate_document_link(
            &mut nav,
            &document,
            super::LinkActivation {
                link: hit.target,
                prepared_offset: hit.prepared_offset,
                external: false,
                pointer: None
            },
            &mut super::MessageLog::default(),
            &mut super::Overlay::None,
            super::ScreenSize {
                width: 100,
                height: 30
            }
        )
        .is_none());
        assert_eq!(
            nav.app.echo_message.as_deref(),
            Some("This link has no source file position")
        );
        assert_eq!(nav.app.current_mark(), before);
    }
    let resource = document.resource();
    assert!(
        resource.origin.is_none()
            && resource.backing_path.is_none()
            && resource.file_stamp.is_none()
    );
}

#[test]
fn registered_generated_context_precedes_a_local_heading() {
    let path = crate::frontend::virtual_path("cards:help").unwrap();
    let document = crate::document::OutlineDocument::from_projection(
        &crate::mode::HELP_MODE,
        crate::document::Projection::plain(std::borrow::Cow::Borrowed(
            "* Here\n[[* Here][local]]\n",
        )),
    )
    .unwrap();
    let app = App::from_document(&document, &path, 100, 30);
    let hit = app.link_hits().pop().unwrap();
    let mut nav = super::navigation::Navigation::new(app, None, false, path);
    let before = nav.app.current_mark();
    let job = super::activate_document_link(
        &mut nav,
        &document,
        super::LinkActivation {
            link: hit.target,
            prepared_offset: hit.prepared_offset,
            external: false,
            pointer: None,
        },
        &mut super::MessageLog::default(),
        &mut super::Overlay::None,
        super::ScreenSize {
            width: 100,
            height: 30,
        },
    );
    assert!(
        job.is_some(),
        "registered resource resolution precedes local lookup"
    );
    assert_eq!(nav.app.current_mark(), before);
    drop(job);
}

#[test]
fn native_document_panel_uses_presented_rows_and_closed_state_guard() {
    use super::window::{FrameId, MouseTarget, WindowId};
    let source = (0..40)
        .map(|i| format!("* Heading {i}\nneedle body {i}\n"))
        .collect::<String>();
    let event = |kind, row| MouseEvent {
        kind,
        row: row as u16,
        column: 3,
        modifiers: KeyModifiers::NONE,
    };
    for mode in [SearchMode::Headings, SearchMode::Lines] {
        for (old, current) in [(12, 30), (30, 12)] {
            let mut app = App::new(&source, Path::new("native-panel.org"), 100, old);
            if mode == SearchMode::Headings {
                app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::ALT));
            } else {
                app.start_search(1);
                for ch in "needle".chars() {
                    app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
                }
            }
            super::SearchSelection::select_index(app.search_mut().unwrap(), 20);
            assert!(app.frame_layout().frame_panel().candidates.height > 0);
            app.reflow(100, current);
            let layout = app.frame_layout();
            let candidates = layout.frame_panel().candidates;
            for offset in [0, candidates.height - 1] {
                super::SearchSelection::select_index(app.search_mut().unwrap(), 20);
                let first = first_visible_match(
                    super::SearchSelection::match_count(app.search().unwrap()),
                    super::SearchSelection::selected_index(app.search().unwrap()),
                    candidates.height,
                );
                app.mouse_in(
                    event(
                        MouseEventKind::Down(MouseButton::Left),
                        candidates.y + offset,
                    ),
                    layout,
                    MouseTarget::Frame(layout.frame),
                );
                assert_eq!(
                    super::SearchSelection::selected_index(app.search().unwrap()),
                    first + offset,
                    "{mode:?} {old}->{current}"
                );
            }
            for row in [
                layout.frame_panel().prompt.y,
                candidates.y + candidates.height,
                layout.echo.y,
            ] {
                super::SearchSelection::select_index(app.search_mut().unwrap(), 20);
                let before = (app.cursor, app.top);
                app.mouse_in(
                    event(MouseEventKind::Down(MouseButton::Left), row),
                    layout,
                    MouseTarget::Frame(layout.frame),
                );
                assert_eq!(
                    super::SearchSelection::selected_index(app.search().unwrap()),
                    20
                );
                assert_eq!((app.cursor, app.top), before);
            }
            super::SearchSelection::select_index(app.search_mut().unwrap(), 20);
            app.mouse_in(
                event(MouseEventKind::ScrollDown, candidates.y),
                layout,
                MouseTarget::Frame(layout.frame),
            );
            assert_eq!(
                super::SearchSelection::selected_index(app.search().unwrap()),
                21
            );
            super::SearchSelection::select_index(app.search_mut().unwrap(), 20);
            app.mouse_in(
                event(MouseEventKind::Down(MouseButton::Left), candidates.y),
                layout,
                MouseTarget::Window(layout.window),
            );
            assert_eq!(
                super::SearchSelection::selected_index(app.search().unwrap()),
                20
            );
            let mut canvas = Canvas::new(100, 30);
            app.draw_in(&mut canvas, layout).unwrap();
            let search = app.search().unwrap();
            let first = first_visible_match(
                super::SearchSelection::match_count(search),
                super::SearchSelection::selected_index(search),
                candidates.height,
            );
            let item = if mode == SearchMode::Lines {
                search.occurrences.at(first).unwrap().row
            } else {
                search.matches[first]
            };
            let expected = if mode == SearchMode::Headings {
                app.outline[item].segments.last().unwrap().1.clone()
            } else {
                app.view.plain_row(item).trim().to_owned()
            };
            assert!(canvas
                .row_text(layout.panel.candidates.y)
                .contains(&expected));
            app.echo_message = None;
            app.hovered_link = None;
            assert!(
                !app.mouse_in(
                    event(MouseEventKind::Moved, candidates.y),
                    layout,
                    MouseTarget::Frame(layout.frame)
                ),
                "unchanged panel hover does not request a frame"
            );
            app.hovered_link = Some((0, 1, 3));
            app.echo_message = Some(super::Echo::transient("hover target".into()));
            assert!(app.mouse_in(
                event(MouseEventKind::Moved, candidates.y),
                layout,
                MouseTarget::Frame(layout.frame)
            ));
            assert!(app.hovered_link.is_none());
            assert!(app.echo_message.is_none());
            app.echo_message = Some("persistent notice".to_owned().into());
            assert!(!app.mouse_in(
                event(MouseEventKind::Moved, candidates.y),
                layout,
                MouseTarget::Frame(layout.frame)
            ));
            assert_eq!(app.echo_message.as_deref(), Some("persistent notice"));
            app.set_search(None);
            let before = (app.cursor, app.top, app.echo_message.clone());
            app.mouse_in(
                event(MouseEventKind::Down(MouseButton::Left), candidates.y),
                layout,
                MouseTarget::Frame(layout.frame),
            );
            assert_eq!((app.cursor, app.top, app.echo_message.clone()), before);
            app.top = 0;
            app.mouse_in(
                event(MouseEventKind::ScrollDown, candidates.y),
                layout,
                MouseTarget::Frame(layout.frame),
            );
            assert_eq!(app.top, 1, "closed native state retains ordinary wheel");
            // Identity mismatch never grants another frame's candidate allocation.
            assert!(!layout.panel_input(MouseTarget::Frame(FrameId(99))));
            assert!(!layout.panel_input(MouseTarget::Window(WindowId::FIRST)));
        }
    }
    let mut app = App::new(&source, Path::new("native-wheel.org"), 100, 12);
    let layout = app.frame_layout();
    app.mouse_in(
        event(MouseEventKind::ScrollDown, layout.echo.y),
        layout,
        MouseTarget::Frame(layout.frame),
    );
    assert_eq!(app.top, 1, "ordinary document wheel remains unbounded");
}

#[test]
fn native_document_zero_panel_never_selects_or_body_clicks() {
    let source = (0..30)
        .map(|i| format!("* Heading {i}\nneedle {i}\n"))
        .collect::<String>();
    let mut app = App::new(&source, Path::new("zero-native.org"), 100, 30);
    app.start_search(1);
    for ch in "needle".chars() {
        app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    let mut layout = app.frame_layout();
    layout.panel.candidates.height = 0;
    for empty in [false, true] {
        if empty {
            app.search_mut().unwrap().matches.clear();
        }
        for kind in [
            MouseEventKind::Down(MouseButton::Left),
            MouseEventKind::ScrollDown,
        ] {
            let before = (app.cursor, app.top, app.search().unwrap().selected);
            app.mouse_in(
                MouseEvent {
                    kind,
                    row: layout.frame_panel().candidates.y as u16,
                    column: 3,
                    modifiers: KeyModifiers::NONE,
                },
                layout,
                super::window::MouseTarget::Frame(layout.frame),
            );
            assert_eq!(
                (app.cursor, app.top, app.search().unwrap().selected),
                before
            );
        }
    }
}

#[test]
fn native_document_mark_fallback_keeps_native_selection_and_wheel_policy() {
    use super::{
        mark_picker::{Action, MarkPicker, Ring},
        navigation::Navigation,
        window::{BodyMinimum, LayoutRequest, MouseTarget, PanelSpace, ResponsivePolicy},
        ScreenSize,
    };
    let source = (0..40)
        .map(|i| format!("* Heading {i}\nneedle {i}\n"))
        .collect::<String>();
    let screen = ScreenSize {
        width: 100,
        height: 30,
    };
    let mut app = App::new(&source, Path::new("native-marks.org"), 100, 30);
    app.start_search(1);
    for ch in "needle".chars() {
        app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    app.search_mut().unwrap().selected = 20;
    let mut nav = Navigation::new(app, None, false, Path::new("native-marks.org").to_owned());
    let document = crate::document::OutlineDocument::org(&source);
    let mut picker = Box::new(MarkPicker::new(&nav, &document, Ring::Buffer));
    picker.matches.clear();
    let layout = ResponsivePolicy::resolve(LayoutRequest::for_screen(
        screen,
        PanelSpace::exact(true, 12),
        BodyMinimum(1),
        false,
    ));
    for (row, target, scrolls) in [
        (
            layout.frame_panel().prompt.y,
            MouseTarget::Frame(layout.frame),
            false,
        ),
        (
            layout.frame_panel().candidates.y,
            MouseTarget::Frame(layout.frame),
            false,
        ),
        (
            layout
                .mouse_body(MouseTarget::Window(layout.window))
                .unwrap()
                .y,
            MouseTarget::Window(layout.window),
            true,
        ),
    ] {
        nav.app.top = 0;
        let input = crossterm::event::Event::Mouse(MouseEvent {
            kind: MouseEventKind::ScrollDown,
            row: row as u16,
            column: 3,
            modifiers: KeyModifiers::NONE,
        });
        picker = match picker.handle_in(input, &mut nav, screen, layout, Some(target)) {
            Action::Keep(picker) => picker,
            _ => panic!("wheel keeps picker"),
        };
        assert_eq!(nav.app.search().unwrap().selected, 20);
        assert_eq!(nav.app.top, usize::from(scrolls));
    }
    nav.app.set_search(None);
    nav.app.top = 0;
    picker.handle_in(
        crossterm::event::Event::Mouse(MouseEvent {
            kind: MouseEventKind::ScrollDown,
            row: layout.frame_panel().prompt.y as u16,
            column: 3,
            modifiers: KeyModifiers::NONE,
        }),
        &mut nav,
        screen,
        layout,
        Some(MouseTarget::Frame(layout.frame)),
    );
    assert_eq!(
        nav.app.top, 1,
        "ordinary Mark fallback wheel stays unbounded"
    );
    nav.app.enter_tree();
    let before = nav.app.tree_cache.as_ref().unwrap().top;
    nav.app.picker_wheel(
        MouseEvent {
            kind: MouseEventKind::ScrollDown,
            row: layout.frame_panel().prompt.y as u16,
            column: 3,
            modifiers: KeyModifiers::NONE,
        },
        layout,
        MouseTarget::Frame(layout.frame),
    );
    assert_eq!(nav.app.tree_cache.as_ref().unwrap().top, before + 1);
    nav.app
        .key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
    for ch in "Heading".chars() {
        nav.app
            .key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    assert!(nav.app.tree_search().is_some());
    nav.app.tree_cache.as_mut().unwrap().top = 0;
    let selected = nav.app.tree_search().unwrap().selected;
    nav.app.mouse_in(
        MouseEvent {
            kind: MouseEventKind::ScrollDown,
            row: layout.frame_panel().prompt.y as u16,
            column: 3,
            modifiers: KeyModifiers::NONE,
        },
        layout,
        MouseTarget::Frame(layout.frame),
    );
    assert_eq!(nav.app.tree_cache.as_ref().unwrap().top, 1);
    assert_eq!(
        nav.app.tree_search().unwrap().selected,
        selected,
        "document tree wheel retains its scroll policy"
    );
}
