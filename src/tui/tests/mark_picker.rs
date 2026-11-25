//! Ring order, labels, asynchronous preparation and parity.

use crate::mode::ModeCapabilities as _;
use crate::tui::buffer::CommandEffects;
use crate::tui::tests::support as appearance;
use crate::tui::{App, Canvas, FileMark, Mark};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEventKind};
use std::path::Path;

#[test]
fn mark_picker_acceptance_keeps_mark_history_and_order() {
    use crate::tui::{
        ScreenSize,
        mark_picker::{Action, Ring},
    };
    let source = "* First\nbody\n* Second\nmore\n* Third\nlast\n";
    let mut app = App::new(source, Path::new("a.org"), 80, 24);
    let marks = [1, 3, 5]
        .into_iter()
        .map(|line| app.mark_for_line(line, 0, 0).unwrap())
        .collect::<Vec<_>>();
    app.buffer.install_fresh_marks(marks.clone());
    let mut nav = test_nav(
        app,
        &crate::tui::GlobalMarkRing::default(),
        Path::new("a.org"),
    );
    let mut picker = crate::tui::mark_picker::MarkPicker::new(
        &nav,
        &crate::document::OutlineDocument::org(source),
        Ring::Buffer,
    );
    picker.wait_for_labels();
    assert_eq!(picker.matches, vec![2, 1, 0]);
    assert_eq!(picker.labels[1].line, "* Second");
    picker.query = "Second".to_owned();
    picker.refresh();
    assert_eq!(picker.matches, vec![1]);
    picker.show_selection(&mut nav, 24);
    picker.preview.settle(&mut nav);
    let global = nav.global_marks.snapshot();
    let screen = ScreenSize {
        width: 80,
        height: 24,
    };
    let layout = nav.app.frame_layout();
    let action = Box::new(picker).handle(
        crate::tui::Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
        &mut nav,
        screen,
        layout,
    );
    assert!(matches!(
        action,
        Action::Accepted(crate::tui::navigation::Visit::Shown)
    ));
    assert_eq!(nav.app.current_mark().unwrap().source_line, 3);
    assert_eq!(nav.window().own_marks(), marks);
    assert_eq!(nav.global_marks.snapshot(), global);
}

#[test]
fn global_marks_mouse_ignores_prompt_and_selects_visible_row() {
    use crate::tui::ScreenSize;
    use crate::tui::window::{FrameLayout, PanelRequest};
    let source = "* First\nBody\n* Second\nBody\n";
    let path = Path::new("marks.org");
    let mut origin = App::new(source, path, 80, 24);
    let first = origin.current_mark().unwrap();
    origin.next_heading();
    let second = origin.current_mark().unwrap();
    origin.buffer.install_fresh_marks(vec![first, second]);
    let mut picker = crate::tui::mark_picker::MarkPicker::new(
        &test_nav(origin, &crate::tui::GlobalMarkRing::default(), path),
        &crate::document::OutlineDocument::org(source),
        crate::tui::mark_picker::Ring::Global,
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
    assert!(!crate::tui::SearchSelection::mouse(
        &mut picker,
        MouseEventKind::Down(MouseButton::Left),
        panel.prompt.y,
        panel.candidates.y,
        rows,
    ));
    assert_eq!(picker.selected, 0);
    assert!(crate::tui::SearchSelection::mouse(
        &mut picker,
        MouseEventKind::Down(MouseButton::Left),
        panel.candidates.y + 1,
        panel.candidates.y,
        rows,
    ));
    assert_eq!(picker.selected, 1);
}

/// A window on `app` at `path`, with `ring` as its global mark ring.
fn test_nav(
    app: App,
    ring: &crate::tui::GlobalMarkRing,
    path: &Path,
) -> crate::tui::navigation::Navigation {
    let nav = crate::tui::navigation::Navigation::new(app, None, false, path.to_owned());
    // Presentation fixtures supply an explicit global marker list. They do not
    // exercise push policy; live navigation tests use the normal writer.
    let supplied = ring.snapshot();
    let supplied = if supplied.is_empty() {
        nav.window()
            .own_marks()
            .into_iter()
            .map(|mark| FileMark::source(path, None, mark))
            .collect()
    } else {
        supplied
    };
    nav.global_marks.edit(|entries| *entries = supplied);
    nav
}

#[test]
fn mark_picker_omits_shared_filename_and_shortens_mixed_filenames() {
    let source = "* Target\n";
    let app = App::new(source, Path::new("same.org"), 80, 24);
    let saved = crate::tui::FileMark {
        target: crate::tui::mark_ring::ReturnTarget::Resource,
        path: Path::new("/tmp/very/long/project/notes/2026-09-26-long-name.org").to_owned(),
        revision: None,
        mark: app.current_mark().unwrap(),
    };
    let label = crate::tui::mark_picker::mark_label(
        &saved,
        source,
        &crate::tui::source_line_offsets(source),
        &crate::document::mode::ORG_MODE,
    );
    let (location, line, context) = crate::tui::mark_picker::mark_picker_row_label(
        &crate::test_fixtures::CATALOG,
        &saved,
        &label,
        28,
        true,
        true,
        1,
    );
    assert_eq!(location, "1");
    assert_eq!(line, "* Target");
    assert!(context.is_empty());
    let (location, line, _) = crate::tui::mark_picker::mark_picker_row_label(
        &crate::test_fixtures::CATALOG,
        &saved,
        &label,
        28,
        false,
        false,
        0,
    );
    assert!(location.ends_with(":1"));
    assert!(!location.contains("/tmp/very/long/"));
    assert_eq!(line, "* Target");
}

#[test]
fn mark_picker_shows_marked_body_line_and_searches_it() {
    let source = "* Parent\n** Child\nFirst body line\nSecond unique line\n";
    let path = std::env::temp_dir().join(format!("pere-mark-body-{}.org", std::process::id()));
    std::fs::write(&path, source).unwrap();
    let app = App::new(source, &path, 80, 24);
    let mark = app.mark_for_line(4, 0, 2).unwrap();
    app.buffer.marks().push(mark);
    let mut nav = test_nav(app, &crate::tui::GlobalMarkRing::default(), &path);
    let mut picker = crate::tui::mark_picker::MarkPicker::new(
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
            crate::tui::ScreenSize {
                width: 80,
                height: 24,
            },
            crate::tui::window::FrameLayout::single(
                crate::tui::ScreenSize {
                    width: 80,
                    height: 24,
                },
                crate::tui::window::PanelRequest {
                    active: true,
                    rows: picker.rows(24),
                },
                1,
            ),
        )
        .unwrap();
    let screen = pere_text::strip_ansi(&drawn.ansi());
    assert!(screen.contains("Second unique line"));
    assert!(screen.contains("· Child"));
    // The preview of the mark lands on its line, which it highlights.
    picker.show_selection(&mut nav, 24);
    picker.preview.settle(&mut nav);
    assert_eq!(nav.app.current_mark().unwrap().source_line, 4);
    let mut drawn = Canvas::new(80, 24);
    nav.app.draw(&mut drawn).unwrap();
    assert!(appearance::has_background(
        &drawn,
        crate::faces::SELECTED_LINE.bg.unwrap()
    ));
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
    let path = std::env::temp_dir().join(format!("pere-mark-resize-{}.org", std::process::id()));
    std::fs::write(&path, &source).unwrap();
    let app = App::new(&source, &path, 100, 30);
    let mark = app.mark_for_line(40, 0, 0).unwrap();
    app.buffer.marks().push(mark);
    let document = crate::document::OutlineDocument::org(&source);
    let mut nav = test_nav(app, &crate::tui::GlobalMarkRing::default(), &path);
    let mut picker = crate::tui::mark_picker::MarkPicker::new(
        &nav,
        &document,
        crate::tui::mark_picker::Ring::Global,
    );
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
    let saved = crate::tui::FileMark {
        target: crate::tui::mark_ring::ReturnTarget::Resource,
        path: Path::new("title.org").to_owned(),
        revision: None,
        mark: app.mark_for_line(1, 0, 0).unwrap(),
    };
    let label = crate::tui::mark_picker::mark_label(
        &saved,
        source,
        &crate::tui::source_line_offsets(source),
        &crate::document::mode::ORG_MODE,
    );
    assert_eq!(label.line, "Project overview");
    assert_eq!(saved.mark.source_line, 1);
}

#[test]
fn mark_picker_uses_raw_markdown_line_instead_of_projected_heading() {
    let path = std::env::temp_dir().join(format!("pere-mark-{}.md", std::process::id()));
    let raw = "# Parent\n## Child\nBody under child\n";
    std::fs::write(&path, raw).unwrap();
    let document = crate::document::OutlineDocument::from_source(
        &crate::document::mode::MARKDOWN_MODE,
        raw,
        &path,
    );
    let app = App::from_document(&document, &path, 80, 24);
    app.buffer.marks().push(app.mark_for_line(2, 0, 1).unwrap());
    let nav = test_nav(app, &crate::tui::GlobalMarkRing::default(), &path);
    let mut picker = crate::tui::mark_picker::MarkPicker::new(
        &nav,
        &document,
        crate::tui::mark_picker::Ring::Global,
    );
    // The raw Markdown line is read off the UI thread.
    assert_eq!(picker.labels[0].line, "…");
    assert!(picker.label_job.is_some());
    picker.wait_for_labels();
    assert_eq!(picker.labels[0].line, "## Child");
    std::fs::remove_file(path).unwrap();
}

#[test]
fn shared_mark_ring_keeps_source_and_outline_marks() {
    let path = std::env::temp_dir().join(format!("pere-source-mark-{}.rs", std::process::id()));
    std::fs::write(&path, "fn first() {}\nfn second() {}\n").unwrap();
    let link = crate::tui::FileLink {
        path: path.clone(),
        revision: None,
        line: Some(2),
        search: None,
        column: None,
    };
    let mut source = crate::tui::SourceView::open(&link, 80, 24).unwrap();
    let ring = crate::tui::GlobalMarkRing::default();
    let outline = App::new("* Origin\n", Path::new("origin.org"), 80, 24);
    ring.push(FileMark::source(
        Path::new("origin.org"),
        None,
        outline.current_mark().unwrap(),
    ));
    ring.push(FileMark::source(&path, None, source.mark()));
    assert_eq!(ring.snapshot().len(), 2);
    let mut nav = crate::tui::navigation::Navigation::new(
        outline,
        None,
        false,
        std::path::PathBuf::from("origin.org"),
    );
    nav.global_marks = ring;
    let mut picker = crate::tui::mark_picker::MarkPicker::new(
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
    assert!(view.mark().source_line == 2 && view.first_viewport_ready());
    // A query with no match drops the preview of the last selection.
    picker.query = "no-such-mark".to_owned();
    picker.refresh();
    picker.show_selection(&mut nav, 24);
    assert!(nav.source_view.is_none(), "the window's own buffer");
    assert_eq!(nav.app.buffer.path(), Path::new("origin.org"));
    picker.preview.restore(&mut nav);
    let ring = std::mem::take(&mut nav.global_marks);
    let before = ring.snapshot();
    source.push_mark(source.mark());
    assert_eq!(
        ring.snapshot(),
        before,
        "an unbound view cannot publish global marks"
    );
    assert_eq!(
        ring.snapshot().first().unwrap().path,
        Path::new("origin.org")
    );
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
        let mut command = crate::worker::git_command();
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
    assert!(
        git(&[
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
        .success()
    );
    assert!(
        git(&["config", "--local", "core.attributesFile", "/dev/null"])
            .status()
            .unwrap()
            .success()
    );
    let output = git(&["rev-parse", "--short", "HEAD"]).output().unwrap();
    let sha = String::from_utf8(output.stdout).unwrap().trim().to_owned();
    let path = pere_core::rules::Pattern::commit_path(&root, &sha);
    let load_path = path.clone();
    let loaded = crate::worker::WorkerJob::spawn("Commit fixture", move |_| {
        Ok(crate::mode::GIT_SHOW_MODE
            .load_special(&load_path, 80)
            .unwrap())
    })
    .wait_result()
    .unwrap()
    .unwrap();
    let (plain, colored) = (loaded.plain, loaded.styled.unwrap());
    assert_eq!(
        plain,
        colored
            .iter()
            .map(|row| format!("{}\n", pere_text::strip_ansi(row)))
            .collect::<String>()
            .into_bytes()
    );
    assert!(String::from_utf8_lossy(&plain).contains("preview fixture"));
    assert!(String::from_utf8_lossy(&plain).contains("record 1999"));
    assert!(colored.iter().any(|line| line.contains("example.txt")));
    assert!(String::from_utf8_lossy(&plain).contains("1 file changed"));
    let delta_available = Command::new("delta")
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success());
    if delta_available {
        // The input file is plain text and commit loading requests
        // --color=never; these escape codes can only come from delta.
        assert!(colored.iter().any(|line| line.contains("\x1b[")));
    } else {
        assert!(colored.iter().all(|line| !line.contains("\x1b[")));
    }
    let outline = crate::source_outline::parse(&crate::mode::GIT_SHOW_MODE, &plain).unwrap();
    let labels: Vec<&str> = outline.iter().map(|symbol| symbol.label.as_str()).collect();
    assert_eq!(labels[0], "Summary: preview fixture");
    assert!(labels.contains(&"example.txt"), "{labels:?}");
    // The commit view draws point's row through the one current-line
    // highlight, over delta's colours.
    let link = crate::tui::FileLink {
        path: path.clone(),
        revision: None,
        line: None,
        search: None,
        column: None,
    };
    let mut view = crate::tui::source_view::SourceView::open(&link, 80, 24).unwrap();
    view.draw(&mut Canvas::new(80, 24)).unwrap();
    view.go_to(3);
    let mut frame = Canvas::new(80, 24);
    view.draw(&mut frame).unwrap();
    let line_rows: Vec<usize> = (1..23)
        .filter(|&y| {
            crate::tui::current_line::cell_background(&frame, y, 0)
                == crate::faces::SELECTED_LINE.bg
        })
        .collect();
    assert_eq!(line_rows.len(), 1, "one current line: {line_rows:?}");
    assert_ne!(
        crate::tui::current_line::cell_background(&frame, line_rows[0], 78),
        crate::faces::SELECTED_LINE.bg
    );
}

#[test]
fn mark_fragments_keep_full_source_custom_keyword_facts() {
    use crate::render::{HeadingDisplay, KeywordMarkers};
    let previous = crate::render::heading_display();
    crate::render::set_heading_display(HeadingDisplay {
        keyword_markers: KeywordMarkers::Complement,
        ..previous
    });
    let text = "#+TODO: NEXT(n) | FIXED(f)\n#+seq_todo: OPEN SHUT\n#+TYP_TODO: BUG | CLOSED\n\n* NEXT Plan\n* FIXED Finished\n* OPEN Work\n* SHUT Complete\n* BUG Investigate\n* CLOSED Resolved\n";
    let whole = crate::document::OutlineDocument::org(text);
    for width in [100, 54] {
        let mut full = crate::render::RenderOutput::default();
        crate::render::Renderer::default().render_document(
            &whole,
            0,
            &crate::render::RenderInput {
                theme: crate::faces::current(),
                source: &whole,
                width,
                color: true,
                folded: &crate::folds::Folds::new(),
                show_drawers: true,
                highlight_source_blocks: true,
                layout: crate::render::ParagraphLayout::for_mode(&crate::document::mode::ORG_MODE),
                literals: whole.literals().view(0..whole.len()),
                todo: None,
                meta: None,
            },
            &mut full,
            None,
            false,
        );
        let source = crate::tui::mark_picker::MarkSource::new(
            &crate::document::mode::ORG_MODE,
            text.to_owned(),
            None,
        );
        for (line, marker) in [(5, "☐"), (6, "☑"), (7, "☐"), (8, "☑"), (9, "☐"), (10, "☑")]
        {
            let row = crate::tui::mark_picker::colored_mark_line(&source, line, width).unwrap();
            let plain = pere_text::strip_ansi(&row);
            let expected = full
                .text
                .lines()
                .nth(full.row_for_line(line).unwrap())
                .unwrap();
            assert_eq!(
                plain,
                pere_text::strip_ansi(expected),
                "line {line} at {width}"
            );
            assert!(plain.contains(marker), "{plain}");
        }
        let other = crate::tui::mark_picker::MarkSource::new(
            &crate::document::mode::ORG_MODE,
            "* NEXT Not declared here\n".to_owned(),
            None,
        );
        let row = crate::tui::mark_picker::colored_mark_line(&other, 1, width).unwrap();
        assert!(!pere_text::strip_ansi(&row).contains('☐'));
    }
    let path = std::env::temp_dir().join(format!("pere-mark-keywords-{}.org", std::process::id()));
    // The active buffer's retained declarations, rather than a newer disk
    // version, must supply facts to either ring's label worker.
    std::fs::write(&path, "* NEXT Different disk interpretation\n").unwrap();
    for ring in [
        crate::tui::mark_picker::Ring::Global,
        crate::tui::mark_picker::Ring::Buffer,
    ] {
        let app = App::new(text, &path, 100, 30);
        app.buffer.marks().push(app.mark_for_line(5, 0, 0).unwrap());
        let nav = test_nav(app, &crate::tui::GlobalMarkRing::default(), &path);
        let mut picker = crate::tui::mark_picker::MarkPicker::new(&nav, &whole, ring);
        picker.wait_for_labels();
        let source = &picker.sources[&(path.clone(), None)];
        let row = crate::tui::mark_picker::colored_mark_line(source, 5, 100).unwrap();
        let plain = pere_text::strip_ansi(&row);
        assert!(plain.contains("☐ NEXT Plan"), "{plain}");
    }
    // A global mark in an external file instead uses that file's declarations.
    std::fs::write(&path, text).unwrap();
    let ring = crate::tui::GlobalMarkRing::default();
    ring.push(crate::tui::FileMark::source(
        &path,
        None,
        Mark::source(None, 6, 0, 0),
    ));
    let app = App::new("* Here\n", Path::new("here.org"), 100, 30);
    let nav = test_nav(app, &ring, Path::new("here.org"));
    let mut picker = crate::tui::mark_picker::MarkPicker::new(
        &nav,
        &crate::document::OutlineDocument::org("* Here\n"),
        crate::tui::mark_picker::Ring::Global,
    );
    picker.wait_for_labels();
    let row =
        crate::tui::mark_picker::colored_mark_line(&picker.sources[&(path.clone(), None)], 6, 100)
            .unwrap();
    assert!(pere_text::strip_ansi(&row).contains("☑ FIXED Finished"));
    std::fs::remove_file(path).unwrap();
    crate::render::set_heading_display(previous);
}

#[test]
fn mark_rows_use_org_and_markdown_render_colors() {
    for (name, source, line) in [
        ("sample.org", "* TODO Review\nText with =code=\n", 1),
        ("sample.md", "# Parent\n## Child\n", 2),
    ] {
        let source = crate::tui::mark_picker::MarkSource::new(
            crate::mode::mode_for(Path::new(name)),
            source.to_owned(),
            None,
        );
        let colored = crate::tui::mark_picker::colored_mark_line(&source, line, 80).unwrap();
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
        let source = crate::tui::mark_picker::MarkSource::new(
            crate::mode::mode_for(Path::new(name)),
            source.to_owned(),
            None,
        );
        let colored = crate::tui::mark_picker::colored_mark_line(&source, 2, 80).unwrap();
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
    use crate::tui::search_ui::selection_key_direction;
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
    let picker = crate::tui::mark_picker::MarkPicker::new(
        &test_nav(
            app,
            &crate::tui::GlobalMarkRing::default(),
            Path::new("a.org"),
        ),
        &crate::document::OutlineDocument::org("* A\n"),
        crate::tui::mark_picker::Ring::Global,
    );
    let half = crate::tui::half_page(picker.rows(24)) as isize;
    let step = |code, modifiers| {
        use crate::tui::search_ui::{SearchKeyAction, interpret_menu_command, menu_test_command};
        let command = menu_test_command(
            crate::tui::keymap::Mode::MarkSearch,
            &crossterm::event::Event::Key(key(code, modifiers)),
        );
        match interpret_menu_command(command, picker.rows(24)) {
            SearchKeyAction::Step { amount, .. } | SearchKeyAction::Page(amount) => Some(amount),
            _ => None,
        }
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
    let path = std::env::temp_dir().join(format!("pere-mark-label-{}.rs", std::process::id()));
    std::fs::write(&path, "fn first() {}\nfn second() {}\n").unwrap();
    let ring = crate::tui::GlobalMarkRing::default();
    ring.push(crate::tui::FileMark::source(
        &path,
        None,
        Mark::source(None, 2, 1, 0),
    ));
    let app = App::new("* Here\n", Path::new("here.org"), 80, 24);
    let mut picker = crate::tui::mark_picker::MarkPicker::new(
        &test_nav(app, &ring, Path::new("here.org")),
        &crate::document::OutlineDocument::org("* Here\n"),
        crate::tui::mark_picker::Ring::Global,
    );
    assert_eq!(picker.labels[0].line, "…");
    picker.wait_for_labels();
    assert_eq!(picker.labels[0].line, "fn second() {}");
    let key = (path.clone(), None);
    let colored = crate::tui::mark_picker::colored_mark_line(&picker.sources[&key], 2, 80).unwrap();
    assert!(colored.contains("\x1b["));
    assert_eq!(pere_text::strip_ansi(&colored), "fn second() {}");
    std::fs::remove_file(path).unwrap();
}

#[test]
fn mark_rows_start_at_their_own_block_only() {
    // A closing fence is not an opener: the paragraph after it renders
    // as text, not as code.
    let markdown = "```\ncode\n```\nplain *emph* line\n";
    let source = crate::tui::mark_picker::MarkSource::new(
        crate::mode::mode_for(Path::new("s.md")),
        markdown.to_owned(),
        None,
    );
    assert_eq!(source.blocks, vec![(1, 3)]);
    let row =
        pere_text::strip_ansi(&crate::tui::mark_picker::colored_mark_line(&source, 4, 80).unwrap());
    assert!(row.contains("plain emph line"), "{row:?}");
    // A longer fence holds a shorter one.
    let nested = "````\n```\ninside\n````\n";
    let source = crate::tui::mark_picker::MarkSource::new(
        crate::mode::mode_for(Path::new("s.md")),
        nested.to_owned(),
        None,
    );
    assert_eq!(source.blocks, vec![(1, 4)]);
    // Org block keywords match in any case.
    let org = "* H\n#+BEGIN_SRC rust\nfn colored() {}\n#+END_SRC\ntext after\n";
    let source = crate::tui::mark_picker::MarkSource::new(
        crate::mode::mode_for(Path::new("s.org")),
        org.to_owned(),
        None,
    );
    assert_eq!(source.blocks, vec![(2, 4)]);
    let row = crate::tui::mark_picker::colored_mark_line(&source, 3, 80).unwrap();
    assert!(pere_text::strip_ansi(&row).contains("fn colored()"));
    let text =
        pere_text::strip_ansi(&crate::tui::mark_picker::colored_mark_line(&source, 5, 80).unwrap());
    assert!(text.contains("text after"));
}
