use super::{FileMark, MarkPicker, MarkSource, file_mark_source};
use crate::document::index::source_line_offsets;
use crate::glyph_width::visible_width;
use crate::tui::{App, Mark, navigation::Navigation};
use std::path::PathBuf;

fn mark_in(path: &str) -> FileMark {
    FileMark {
        target: crate::tui::mark_ring::ReturnTarget::Resource,
        path: PathBuf::from(path),
        revision: None,
        mark: Mark {
            exact: None,
            heading_offset: None,
            line_in_heading: 0,
            source_line: 3,
            source_column: 1,
            visual_row: 0,
            screen_offset: 0,
        },
    }
}

use super::preview_mark;
use crate::tui::OutlineDocument;
use crate::tui::motion::PointMotion;

#[test]
fn accepting_an_empty_mark_picker_publishes_the_shared_notice() {
    use crate::tui::window::{FrameLayout, PanelRequest};
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};

    let path = PathBuf::from("/nonexistent/pere-empty-mark-picker.org");
    let document =
        OutlineDocument::from_source(&crate::document::mode::ORG_MODE, "* Origin\n", &path);
    let app = App::from_document(&document, &path, 80, 24);
    let mut nav = Navigation::new(app, None, false, path);
    let picker = Box::new(MarkPicker::new(&nav, &document, super::Ring::Global));
    let size = crate::tui::ScreenSize {
        width: 80,
        height: 24,
    };
    let layout = FrameLayout::single(
        size,
        PanelRequest {
            active: true,
            rows: 10,
        },
        1,
    );
    let action = picker.handle(
        Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
        &mut nav,
        size,
        layout,
    );
    assert!(matches!(action, super::Action::Keep(_)));
    assert_eq!(nav.app.echo_message.as_deref(), Some("No match"));
}

fn mark_at_line(line: usize) -> FileMark {
    let mut saved = mark_in("/tmp/preview.org");
    saved.mark.source_line = line;
    saved
}

fn preview_rows(text: &str, line: usize, height: usize) -> (App, Vec<String>) {
    let source = OutlineDocument::from_source(
        &crate::document::mode::ORG_MODE,
        text,
        std::path::Path::new("/tmp/preview.org"),
    );
    let app = preview_mark(&mark_at_line(line), &source, 60, height, 6);
    let top = usize::try_from(app.window_rows().top.max(0)).unwrap();
    let rows = app
        .rows()
        .iter()
        .skip(top)
        .take(height)
        .map(|row| pere_text::strip_ansi(row))
        .collect();
    (app, rows)
}

#[test]
fn mark_preview_includes_the_text_above_a_mark_near_its_heading() {
    let text = "Preamble one\nPreamble two\n\n* First\nfirst body\nMARK here\nmore\n\n\
                    * Second\nsecond body\n\n* Last\ntail\nMARKEOF\n";
    let line = |needle: &str| text.lines().position(|l| l.contains(needle)).unwrap() + 1;
    let source = OutlineDocument::from_source(
        &crate::document::mode::ORG_MODE,
        text,
        std::path::Path::new("/tmp/preview.org"),
    );
    // Heading offsets share the byte space of the zoomed section.
    let section = crate::tui::zoom_source_section(
        &source,
        &crate::navigation_target::InitialTarget::Jump(crate::navigation_target::JumpTarget::Line(
            line("MARK here"),
        )),
    )
    .unwrap();
    let section_start =
        pere_text::checked_substr_range(&source, section, "section borrows from source").start;
    assert!(
        source
            .outline()
            .unwrap()
            .range(0..source.len(), true)
            .any(|heading| heading.offset == section_start)
    );
    let (app, rows) = preview_rows(text, line("MARK here"), 24);
    assert!(rows.iter().any(|r| r.contains("MARK here")), "{rows:?}");
    assert!(rows.iter().any(|r| r.contains("Preamble")), "{rows:?}");
    // The crop starts at the file start; both bases follow its final start.
    assert_eq!(app.source_byte_base(), 0);
    assert_eq!(app.source_line_base, 0);
    // At the end of the file the previous section fills the rows above.
    let (app, rows) = preview_rows(text, line("MARKEOF"), 12);
    assert!(rows.iter().any(|r| r.contains("MARKEOF")), "{rows:?}");
    assert!(rows.iter().any(|r| r.contains("MARKEOF")), "{rows:?}");
    let prepared: Vec<String> = app
        .rows()
        .iter()
        .map(|row| pere_text::strip_ansi(row))
        .collect();
    assert!(
        prepared.iter().any(|r| r.contains("first body")),
        "{prepared:?}"
    );
    assert!(
        !prepared.iter().any(|r| r.contains("Preamble")),
        "{prepared:?}"
    );
    // Only "* First" leaves the half window of lines before the mark.
    assert_eq!(app.source_line_base, line("* First") - 1);
    assert_eq!(app.source_byte_base(), text.find("* First").unwrap());
}

#[test]
fn mark_preview_does_not_reach_back_past_the_bound() {
    let mut text = String::from("* Huge\n");
    for index in 0..200 {
        text.push_str(&format!("huge line {index}\n\n"));
    }
    text.push_str("* Near\nNEARMARK\n");
    let line = text.lines().position(|l| l.contains("NEARMARK")).unwrap() + 1;
    let (app, rows) = preview_rows(&text, line, 12);
    assert!(rows.iter().any(|r| r.contains("NEARMARK")), "{rows:?}");
    // The nearest previous heading is further back than the bound allows.
    assert_eq!(app.source_byte_base(), text.find("* Near").unwrap());
    assert!(!rows.iter().any(|r| r.contains("huge line")), "{rows:?}");
}

#[test]
fn mark_preview_in_the_preamble_keeps_the_whole_document() {
    let text = "Pre one\nPRE two\n\n* First\nbody\n";
    let (app, rows) = preview_rows(text, 2, 12);
    assert!(rows.iter().any(|r| r.contains("Pre one")), "{rows:?}");
    assert_eq!(app.source_byte_base(), 0);
}

#[test]
fn repeated_marks_collapse_only_at_one_saved_location() {
    let (_, first, second) = crate::tui::mark_ring::test_support::same_row_marks("rep.org");
    let saved = |mark: &Mark| FileMark {
        target: crate::tui::mark_ring::ReturnTarget::Resource,
        path: PathBuf::from("rep.org"),
        revision: None,
        mark: mark.clone(),
    };
    let mut candidates = vec![saved(&first), saved(&second)];
    super::drop_repeated_marks(&mut candidates);
    assert_eq!(candidates.len(), 2, "two bytes of one row stay separate");
    candidates.push(saved(&first));
    super::drop_repeated_marks(&mut candidates);
    assert_eq!(candidates, vec![saved(&second), saved(&first)]);
}

#[test]
fn file_mark_preview_retains_the_loaded_resource_snapshot() {
    let fixture = crate::test_fixtures::FixtureDir::new(&[("notes.org", b"* Preview\n")]);
    let path = fixture.path().join("notes.org");
    let mark = mark_in(path.to_str().unwrap());
    let actual_mark = mark.clone();
    let actual = crate::worker::WorkerJob::spawn("Mark preview call site", move |_| {
        file_mark_source(&actual_mark).map_err(|error| error.to_string())
    })
    .wait_result()
    .unwrap();
    assert_eq!(actual.resource().text().unwrap(), "* Preview\n");
    let prepared = crate::worker::WorkerJob::spawn("Mark preview load", move |_| {
        let link = super::super::FileLink {
            path: mark.path.clone(),
            revision: mark.revision.clone(),
            line: None,
            search: None,
            column: None,
        };
        let envelope = super::super::load_resource_envelope(&link, None, 120)
            .map_err(|error| error.to_string())?;
        let captured = std::sync::Arc::clone(&envelope.resource);
        let prepared =
            super::prepare_file_mark_envelope(envelope, &crate::test_fixtures::catalog())
                .map_err(|error| error.to_string())?;
        Ok((prepared, captured))
    })
    .wait_result()
    .unwrap();
    let (prepared, captured) = prepared;
    let resource = prepared.resource();
    assert!(std::sync::Arc::ptr_eq(resource, &captured));
    assert_eq!(resource.text().unwrap(), "* Preview\n");
    let stamp = crate::resource::FileStamp::from_metadata(&std::fs::metadata(&path).unwrap());
    assert_eq!(resource.file_stamp.as_ref(), Some(&stamp));
    assert!(!resource.observe_disk(&crate::resource::DiskState::Present(stamp)));
}

#[test]
fn mark_preview_rejects_a_file_changed_after_read() {
    let fixture = crate::test_fixtures::FixtureDir::new(&[("notes.org", b"* Before\n")]);
    let path = fixture.path().join("notes.org");
    let mark = mark_in(path.to_str().unwrap());
    let result = crate::worker::WorkerJob::spawn("Mark preview race", move |_| {
        let link = super::super::FileLink {
            path: mark.path.clone(),
            revision: mark.revision.clone(),
            line: None,
            search: None,
            column: None,
        };
        super::super::load_resource_envelope_after(&link, None, 120, || {
            std::thread::sleep(std::time::Duration::from_millis(20));
            std::fs::write(&link.path, b"* After!\n").unwrap();
        })
        .map(|envelope| envelope.resource.text().unwrap().to_owned())
        .map_err(|error| error.to_string())
    })
    .wait_result();
    assert!(
        result.is_err(),
        "mark preview admitted bytes from a stale generation"
    );
    assert_eq!(std::fs::read(path).unwrap(), b"* After!\n");
}

#[test]
fn hidden_metadata_subtrees_are_separate_from_folds_and_revealed_drawers() {
    let mode = crate::mode::mode_for(std::path::Path::new("test.org"));
    let text = "* Parent\n** COMMENT private\nsecret\n*** Child\nsecret too\n** meta\nnested metadata remains visible\n* meta\ntop-level metadata hidden\n* Folded\nbody\n* Visible\nbody\n";
    let hidden = MarkSource::new_with_drawers(mode, text.to_owned(), None, false);
    assert!(!hidden.mark_is_visible(2));
    assert!(!hidden.mark_is_visible(4));
    assert!(hidden.mark_is_visible(6));
    assert!(!hidden.mark_is_visible(8));
    assert!(hidden.mark_is_visible(10));
    assert!(hidden.mark_is_visible(12));

    let revealed = MarkSource::new_with_drawers(mode, text.to_owned(), None, true);
    assert!(revealed.hidden_metadata.is_empty());
    assert!(revealed.mark_is_visible(2));
    assert!(revealed.mark_is_visible(4));
    assert!(revealed.mark_is_visible(8));
}

#[test]
fn visible_mark_does_not_label_its_hidden_metadata_context() {
    let saved = mark_in("test.org");
    let mut saved = saved;
    saved.mark.source_line = 5;
    saved.mark.heading_offset = Some(0);
    saved.mark.line_in_heading = 4;
    let source = "* COMMENT private\nsecret\n* Visible\nbody\nvisible text\n";
    let offsets = source_line_offsets(source);
    let hidden = MarkSource::new_with_drawers(
        crate::mode::mode_for(std::path::Path::new("test.org")),
        source.to_owned(),
        None,
        false,
    );
    let label = super::mark_label_with_visibility(
        &saved,
        source,
        &offsets,
        &hidden.hidden_metadata,
        hidden.title.as_ref(),
    );
    assert_eq!(label.line, "visible text");
    assert!(label.context.is_empty());
}

#[test]
fn title_labels_follow_the_retained_mode_not_the_path_suffix() {
    let source = "#+title: Project *overview*\n\nBody\n";
    let offsets = source_line_offsets(source);
    let mut saved = mark_in("extensionless");
    saved.mark.source_line = 1;
    let org = MarkSource::new(&crate::document::mode::ORG_MODE, source.to_owned(), None);
    let org_label = super::mark_label_with_visibility(
        &saved,
        source,
        &offsets,
        &org.hidden_metadata,
        org.title.as_ref(),
    );
    assert_eq!(org_label.line, "Project overview");

    saved.path = PathBuf::from("fundamental.org");
    let fundamental = MarkSource::new(
        &pere_syntax::prog::FUNDAMENTAL_MODE,
        source.to_owned(),
        None,
    );
    let fundamental_label = super::mark_label_with_visibility(
        &saved,
        source,
        &offsets,
        &fundamental.hidden_metadata,
        fundamental.title.as_ref(),
    );
    assert_eq!(fundamental_label.line, "#+title: Project *overview*");
}

#[test]
fn drawn_org_title_mark_uses_cached_display_title() {
    use crate::tui::{
        Canvas, ScreenSize,
        window::{FrameLayout, PanelRequest},
    };

    let source = "#+title: Project *overview*\n\nBody\n";
    let path = PathBuf::from("extensionless");
    let document = crate::document::OutlineDocument::org(source);
    let app = App::from_document(&document, &path, 80, 24);
    app.buffer.marks().push(app.mark_for_line(1, 0, 0).unwrap());
    let nav = Navigation::new(app, None, false, path);
    let mut picker = MarkPicker::new(&nav, &document, super::Ring::Buffer);
    picker.wait_for_labels();

    let size = ScreenSize {
        width: 80,
        height: 24,
    };
    let layout = FrameLayout::single(
        size,
        PanelRequest {
            active: true,
            rows: 3,
        },
        1,
    );
    let mut canvas = Canvas::new(size.width, size.height);
    picker.draw(&mut canvas, size, layout).unwrap();
    let row = pere_text::strip_ansi(&canvas.row_text(layout.panel.candidates.y));
    assert!(row.contains("Project overview"), "{row:?}");
    assert!(!row.contains("#+title:"), "{row:?}");
    assert_eq!(
        picker.labels[0].colored.as_deref(),
        Some("Project overview")
    );

    let cached_title = picker.labels[0].colored.as_ref().unwrap();
    let cached_title_ptr = cached_title.as_ptr();
    picker.sources.clear();
    const WARM_DRAWS: usize = 32;
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..WARM_DRAWS {
            picker.draw(&mut canvas, size, layout).unwrap();
        }
    });
    let warm_row = pere_text::strip_ansi(&canvas.row_text(layout.panel.candidates.y));
    assert_eq!(warm_row, row);
    assert_eq!(
        picker.labels[0].colored.as_ref().unwrap().as_ptr(),
        cached_title_ptr
    );
    // Shared prompt and row painting currently make nine allocations
    // per draw in this fixture; the title cache adds no lookup/key cost.
    const WARM_DRAW_ALLOCATIONS: u64 = 9;
    assert_eq!(
        allocations,
        WARM_DRAWS as u64 * WARM_DRAW_ALLOCATIONS,
        "warm title-row draw allocations across {WARM_DRAWS} frames"
    );

    picker.labels[0].colored = None;
    let (_, uncached_allocations) = crate::alloc_count::count_allocations(|| {
        picker.draw(&mut canvas, size, layout).unwrap();
    });
    assert!(
        uncached_allocations > WARM_DRAW_ALLOCATIONS,
        "uncached title-row draw should include its source-key allocation"
    );
}

fn external_mark_picker(
    current_path: &std::path::Path,
    current_text: &str,
    mode: &'static pere_core::mode::MajorMode,
    size: (usize, usize),
    marks: &[(PathBuf, usize, usize, Option<usize>)],
    configure: impl FnOnce(&mut App),
) -> (OutlineDocument, Navigation, MarkPicker) {
    let doc = OutlineDocument::from_source(mode, current_text, current_path);
    let mut app = App::from_document(&doc, current_path, size.0, size.1);
    configure(&mut app);
    let nav = Navigation::new(app, None, false, current_path.to_owned());
    for (path, line, line_in_heading, heading_offset) in marks {
        let mut saved = mark_in(path.to_str().unwrap());
        saved.mark.source_line = *line;
        saved.mark.line_in_heading = *line_in_heading;
        saved.mark.heading_offset = *heading_offset;
        nav.global_marks.edit(|entries| entries.push(saved));
    }
    let picker = MarkPicker::new(&nav, &doc, super::Ring::Global);
    (doc, nav, picker)
}

#[test]
fn external_labels_follow_loaded_modes_and_withhold_failed_reads() {
    let fixture = crate::test_fixtures::FixtureDir::new(&[
        ("current.org", b"* Current\n"),
        (
            "fundamental.org",
            b"# -*- mode: fundamental -*-\n* COMMENT private\nvisible mark\n",
        ),
        (
            "org.txt",
            b"# -*- mode: org -*-\n* COMMENT private\nhidden mark\n",
        ),
    ]);
    let current = fixture.path().join("current.org");
    let marks = ["fundamental.org", "org.txt", "missing.org"]
        .map(|name| (fixture.path().join(name), 3, 0, None));
    let (_doc, _nav, mut picker) = external_mark_picker(
        &current,
        "* Current\n",
        &crate::document::mode::ORG_MODE,
        (80, 24),
        &marks,
        |_| {},
    );
    picker.wait_for_labels();
    for (name, expected) in [
        ("fundamental.org", Some(true)),
        ("org.txt", Some(false)),
        ("missing.org", None),
    ] {
        let index = picker
            .candidates
            .iter()
            .position(|mark| mark.path.ends_with(name))
            .unwrap();
        assert_eq!(picker.eligible[index], expected, "{name}");
        assert_eq!(
            picker.matches.contains(&index),
            expected == Some(true),
            "{name}"
        );
        if name == "fundamental.org" {
            assert_eq!(picker.labels[index].line, "visible mark");
        }
    }
    assert!(picker.label_error);
}

#[test]
fn external_label_uses_provider_mime() {
    if !crate::test_fixtures::run_isolated(
        "tui::mark_picker::tests::external_label_uses_provider_mime",
        |_| {},
    ) {
        return;
    }
    use std::io::Write;
    use std::os::fd::IntoRawFd;
    use std::os::unix::net::UnixStream;
    let (socket, mut controller) = UnixStream::pair().unwrap();
    let init = serde_json::json!({
        "jsonrpc": "2.0", "id": "controller:init", "method": "session.initialize",
        "params": {"version": 1, "providers": [{"id": "cards", "schemes": ["vfs"],
            "scopes": ["vfs://cards"], "capabilities": ["read", "resolve"]}],
            "limits": {"record_bytes": 2097152, "pending_requests": 32},
            "initial_resource": {"uri": "vfs://cards/label.txt",
                "canonical_uri": "vfs://cards/label.txt", "revision": "v1",
                "text": "* COMMENT private\nhidden mark\n", "mime": "text/org"}}
    });
    writeln!(controller, "{init}").unwrap();
    let connection = crate::frontend::connect_for_print(socket.into_raw_fd()).unwrap();
    let path = crate::frontend::virtual_path("vfs://cards/label.txt").unwrap();
    let mut mark = mark_in(path.to_str().unwrap());
    mark.mark.source_line = 2;
    let mut pending = super::PendingMarkFiles::new();
    pending
        .entry((path, None))
        .or_default()
        .marks
        .push((0, mark));
    let loaded = crate::worker::WorkerJob::spawn("MIME mark label", move |permit| {
        super::load_mark_sources(
            &std::sync::Arc::new(super::super::keymap::registry::Registry::default()),
            permit,
            pending,
            80,
            || permit.check(),
        )
    })
    .wait_result()
    .unwrap();
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].eligibility, [(0, false)]);
    assert!(loaded[0].labels.is_empty());
    drop(connection);
}

#[test]
fn async_file_labels_filter_hidden_marks_and_keep_the_selected_identity() {
    use crate::tui::mark_picker::Ring;
    use std::fs;

    let root = std::env::temp_dir().join(format!("pere-c253-picker-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    let current_path = root.join("current.org");
    let external_path = root.join("external.org");
    let current_text = "* COMMENT private\nsecret\n** Child\nsecret too\n* Current\ncurrent body\n* Folded\nordinary fold body\n";
    let external_text = "* COMMENT private\nsecret\n** Child\nsecret too\n* Parent\n** meta\nnested meta\n* meta\ntop-level meta\n* Visible\nbody\nvisible line\n";
    fs::write(&current_path, current_text).unwrap();
    fs::write(&external_path, external_text).unwrap();

    let folded_heading = current_text.find("* Folded").unwrap();
    let mut marks: Vec<_> = [(1, 0), (3, 1), (7, 1), (9, 0), (12, 11)]
        .into_iter()
        .map(|(line, within)| (external_path.clone(), line, within, Some(0)))
        .collect();
    marks.push((current_path.clone(), 3, 2, Some(0)));
    // r reads only its supplied global list; these presentation rows are not
    // implicitly taken from the local marks configured below.
    marks.push((current_path.clone(), 1, 0, Some(0)));
    marks.push((current_path.clone(), 8, 1, Some(folded_heading)));
    let (current_doc, nav, mut picker) = external_mark_picker(
        &current_path,
        current_text,
        &pere_syntax::prog::FUNDAMENTAL_MODE,
        (100, 30),
        &marks,
        |app| {
            app.folded
                .set(folded_heading, Some(crate::folds::Fold::Subtree));
            app.buffer.marks().push(Mark {
                exact: None,
                heading_offset: Some(0),
                line_in_heading: 0,
                source_line: 1,
                source_column: 1,
                visual_row: 0,
                screen_offset: 0,
            });
            app.buffer.marks().push(Mark {
                exact: None,
                heading_offset: Some(folded_heading),
                line_in_heading: 1,
                source_line: 8,
                source_column: 1,
                visual_row: 0,
                screen_offset: 0,
            });
        },
    );
    let ring_before = nav.global_marks.snapshot();
    let own_mark_count = nav.window().own_marks().len();

    assert!(picker.label_job.is_some());
    assert_eq!(picker.listed, picker.matches.len());
    let selected_identity = picker.candidates[picker.matches[picker.selected]].clone();
    assert_eq!(selected_identity.path, current_path);

    picker.wait_for_labels();
    let matched_lines: Vec<usize> = picker
        .matches
        .iter()
        .map(|index| picker.candidates[*index].mark.source_line)
        .collect();
    assert_eq!(matched_lines, [8, 1, 3, 12, 7]);
    assert_eq!(picker.listed, 5);
    assert_eq!(
        picker.candidates[picker.matches[picker.selected]],
        selected_identity
    );
    for hidden_line in [1, 3, 9] {
        let index = picker
            .candidates
            .iter()
            .position(|saved| saved.path == external_path && saved.mark.source_line == hidden_line)
            .unwrap();
        assert!(!picker.matches.contains(&index));
        assert_eq!(picker.labels[index].line, "…");
        assert!(picker.labels[index].context.is_empty());
    }
    let visible_with_hidden_context = picker
        .candidates
        .iter()
        .position(|saved| saved.path == external_path && saved.mark.source_line == 12)
        .unwrap();
    assert!(
        picker.labels[visible_with_hidden_context]
            .context
            .is_empty()
    );
    assert_eq!(nav.global_marks.snapshot(), ring_before);
    assert_eq!(nav.window().own_marks().len(), own_mark_count);

    let buffer_picker = MarkPicker::new(&nav, &current_doc, Ring::Buffer);
    assert_eq!(buffer_picker.matches.len(), 2);
    assert_eq!(buffer_picker.listed, 2);
    assert_eq!(
        buffer_picker.candidates[buffer_picker.matches[0]]
            .mark
            .source_line,
        8
    );
    assert_eq!(
        buffer_picker.candidates[buffer_picker.matches[0]].path,
        current_path
    );
    assert!(buffer_picker.label_job.is_none());
    assert_eq!(nav.global_marks.snapshot(), ring_before);
    assert_eq!(nav.window().own_marks().len(), own_mark_count);

    picker.label_job.take();
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn active_org_marks_use_retained_bytes_and_the_active_drawer_setting() {
    use crate::tui::{App, mark_picker::Ring, navigation::Navigation};
    use std::fs;

    let root = std::env::temp_dir().join(format!("pere-c253-current-org-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    let path = root.join("current.org");
    let raw = "* COMMENT private\nsecret\n** Child\nchild secret\n* Parent\n** meta\nnested metadata visible\n* meta\ntop-level metadata\n* Folded\nordinary fold body\n";
    fs::write(&path, raw).unwrap();
    let document =
        crate::document::OutlineDocument::from_source(&crate::document::mode::ORG_MODE, raw, &path);
    let mut app = App::from_document(&document, &path, 100, 30);
    let folded_heading = raw.find("* Folded").unwrap();
    app.folded
        .set(folded_heading, Some(crate::folds::Fold::Subtree));
    for (source_line, heading_offset, line_in_heading) in [
        (1, 0, 0),
        (4, 0, 3),
        (7, 0, 1),
        (9, 0, 0),
        (11, folded_heading, 1),
    ] {
        app.buffer.marks().push(Mark {
            exact: None,
            heading_offset: Some(heading_offset),
            line_in_heading,
            source_line,
            source_column: 1,
            visual_row: 0,
            screen_offset: 0,
        });
    }
    let mut nav = Navigation::new(app, None, false, path.clone());
    let ring_before = nav.window().own_marks();
    fs::write(&path, "* Disk has changed\ndisk text\n").unwrap();

    let mut hidden = MarkPicker::new(&nav, &document, Ring::Buffer);
    assert!(hidden.label_job.is_some());
    assert!(hidden.matches.is_empty());
    assert_eq!(hidden.listed, 0);
    assert!(hidden.labels.iter().all(|label| label.line == "…"));
    hidden.wait_for_labels();
    let visible_lines: Vec<usize> = hidden
        .matches
        .iter()
        .map(|index| hidden.candidates[*index].mark.source_line)
        .collect();
    assert_eq!(visible_lines, [11, 7]);
    assert!(
        hidden
            .labels
            .iter()
            .any(|label| label.line == "nested metadata visible")
    );
    assert!(
        hidden
            .labels
            .iter()
            .all(|label| !label.line.contains("Disk has changed"))
    );
    assert_eq!(nav.window().own_marks(), ring_before);

    nav.app.show_drawers = true;
    let mut shown = MarkPicker::new(&nav, &document, Ring::Buffer);
    shown.wait_for_labels();
    assert_eq!(shown.matches.len(), 5);
    assert!(
        shown
            .labels
            .iter()
            .any(|label| label.line == "* COMMENT private")
    );
    assert!(
        shown
            .labels
            .iter()
            .any(|label| label.line == "top-level metadata")
    );
    assert_eq!(nav.window().own_marks(), ring_before);
    shown.label_job.take();
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn failed_async_labels_stay_withheld_and_report_the_failure() {
    use std::fs;

    let root = std::env::temp_dir().join(format!("pere-c253-worker-error-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    let current_path = root.join("current.org");
    let external_path = root.join("external.org");
    let current_text = "* Current\nbody\n";
    fs::write(&current_path, current_text).unwrap();
    fs::write(
        &external_path,
        "* COMMENT private\nsecret\n* Visible\nbody\n",
    )
    .unwrap();
    let (_current_doc, _nav, mut picker) = external_mark_picker(
        &current_path,
        current_text,
        &crate::document::mode::ORG_MODE,
        (80, 24),
        &[(external_path.clone(), 4, 0, Some(0))],
        |_| {},
    );
    let external_index = picker
        .candidates
        .iter()
        .position(|saved| saved.path == external_path)
        .unwrap();
    picker.label_job = Some(super::super::async_open::WorkerJob::spawn(
        "mark label error fixture",
        |_permit| Err("fixture failure".to_owned()),
    ));
    picker.wait_for_labels();
    assert!(picker.label_error);
    assert_eq!(picker.eligible[external_index], None);
    assert!(!picker.matches.contains(&external_index));
    assert_eq!(picker.labels[external_index].line, "…");

    let size = crate::tui::ScreenSize {
        width: 80,
        height: 24,
    };
    let layout = crate::tui::window::FrameLayout::single(
        size,
        crate::tui::window::PanelRequest {
            active: true,
            rows: 2,
        },
        2,
    );
    let mut canvas = crate::tui::canvas::Canvas::new(size.width, size.height);
    picker.draw(&mut canvas, size, layout).unwrap();
    assert!(
        canvas
            .row_text(layout.panel.prompt.y)
            .contains("labels unavailable")
    );
    picker.label_job.take();
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn fundamental_mode_keeps_org_looking_mark_lines_literal() {
    use crate::tui::{App, mark_picker::Ring, navigation::Navigation};
    use std::fs;

    let root = std::env::temp_dir().join(format!("pere-c253-fundamental-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    let path = root.join("literal.org");
    let raw = "* COMMENT literal source\nsecret text\n";
    fs::write(&path, raw).unwrap();
    let doc = crate::document::OutlineDocument::from_source(
        &pere_syntax::prog::FUNDAMENTAL_MODE,
        raw,
        &path,
    );
    let app = App::from_document(&doc, &path, 80, 24);
    app.buffer.marks().push(app.mark_for_line(1, 0, 0).unwrap());
    let nav = Navigation::new(app, None, false, path.clone());

    let picker = MarkPicker::new(&nav, &doc, Ring::Buffer);
    assert_eq!(picker.matches.len(), 1);
    assert!(picker.label_job.is_none());
    assert!(
        picker.labels[picker.matches[0]]
            .line
            .contains("COMMENT literal source")
    );
    assert_eq!(picker.labels[picker.matches[0]].context, "");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn source_view_mark_picker_uses_the_retained_raw_resource() {
    use crate::tui::{App, Event, FileLink, SourceView, mark_picker::Ring, navigation::Navigation};
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use std::fs;

    let root = std::env::temp_dir().join(format!("pere-c253-source-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    let path = root.join("literal.org");
    let raw = "* COMMENT literal source\nsecret text\n";
    fs::write(&path, raw).unwrap();
    let startup =
        crate::document::OutlineDocument::from_source(&crate::document::mode::ORG_MODE, raw, &path);
    let app = App::from_document(&startup, &path, 80, 24);
    let mut nav = Navigation::new(app, None, false, path.clone());
    let link = FileLink {
        path: path.clone(),
        revision: None,
        line: None,
        search: None,
        column: None,
    };
    let mut view =
        SourceView::open_in_mode(&link, &pere_syntax::prog::FUNDAMENTAL_MODE, 80, 24).unwrap();
    view.handle(Event::Key(KeyEvent::new(
        KeyCode::Char('G'),
        KeyModifiers::NONE,
    )));
    nav.install_initial_source(view);

    let picker = MarkPicker::new(&nav, &startup, Ring::Buffer);
    assert_eq!(picker.matches.len(), 1);
    assert!(picker.label_job.is_none());
    assert!(
        picker.labels[picker.matches[0]]
            .line
            .contains("COMMENT literal source")
    );
    assert!(!nav.app.show_drawers);
    nav.app.show_drawers = true;
    let picker_with_shell_drawers = MarkPicker::new(&nav, &startup, Ring::Buffer);
    assert!(nav.app.show_drawers);
    assert_eq!(picker_with_shell_drawers.matches.len(), 1);
    assert_eq!(
        picker_with_shell_drawers.labels[picker_with_shell_drawers.matches[0]].line,
        picker.labels[picker.matches[0]].line
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn drawn_mark_context_uses_measured_line_and_inclusive_budget() {
    use crate::tui::window::{FrameLayout, PanelRequest};
    use crate::tui::{App, Canvas, ScreenSize, navigation::Navigation};
    let source = "* Heading\nbody\n";
    let path = PathBuf::from("context.org");
    let app = App::new(source, &path, 54, 30);
    app.buffer.marks().push(app.mark_for_line(2, 0, 0).unwrap());
    let nav = Navigation::new(app, None, false, path);
    let document = crate::document::OutlineDocument::org(source);
    let mut picker = MarkPicker::new(&nav, &document, super::Ring::Buffer);
    picker.wait_for_labels();
    picker.labels[0].line = "界".into();
    picker.labels[0].colored = Some("\x1b[31m界\x1b[0m".into());
    picker.labels[0].context = "Parent".into();
    // Single-file location is line 2: 1+2+2+3+6 cells, plus reserved cell.
    for width in [14, 15] {
        let size = ScreenSize { width, height: 30 };
        let layout = FrameLayout::single(
            size,
            PanelRequest {
                active: true,
                rows: 1,
            },
            1,
        );
        let mut canvas = Canvas::new(width, 30);
        picker.draw(&mut canvas, size, layout).unwrap();
        assert_eq!(
            canvas.row_text(layout.panel.candidates.y).contains("·"),
            width == 15
        );
    }
}

#[test]
fn location_formatter_keeps_full_boundary_and_single_file_revision() {
    let saved = mark_in("/long/directory/name.org");
    let label = super::MarkLabel {
        location: "directory/name.org:1".into(),
        line: "界 body".into(),
        context: "Parent".into(),
        colored: None,
    };
    let boundary = visible_width(&label.location) + 2 + visible_width(&label.line);
    let full = super::mark_picker_row_label(
        &crate::test_fixtures::CATALOG,
        &saved,
        &label,
        boundary,
        false,
        false,
        0,
    );
    assert_eq!(full.0, label.location);
    let compact = super::mark_picker_row_label(
        &crate::test_fixtures::CATALOG,
        &saved,
        &label,
        boundary - 1,
        false,
        false,
        0,
    );
    assert_ne!(compact.0, label.location);
    assert_eq!(
        (compact.1, compact.2),
        (label.line.clone(), label.context.clone())
    );
    let single = super::mark_picker_row_label(
        &crate::test_fixtures::CATALOG,
        &saved,
        &label,
        0,
        true,
        true,
        3,
    );
    assert_eq!(single.0, format!("{:>3}", saved.mark.source_line));
}

#[test]
fn single_file_mark_lines_align_to_the_cached_number_width() {
    let label = super::MarkLabel {
        location: String::new(),
        line: "line".into(),
        context: String::new(),
        colored: None,
    };
    let mut saved = FileMark {
        target: crate::tui::mark_ring::ReturnTarget::Resource,
        path: PathBuf::from("marks.org").to_owned(),
        revision: None,
        mark: Mark {
            exact: None,
            heading_offset: None,
            line_in_heading: 0,
            source_line: 1,
            source_column: 0,
            visual_row: 0,
            screen_offset: 0,
        },
    };
    let labels: Vec<String> = [1, 39, 940]
        .into_iter()
        .map(|number| {
            saved.mark.source_line = number;
            super::mark_picker_row_label(
                &crate::test_fixtures::CATALOG,
                &saved,
                &label,
                0,
                true,
                true,
                3,
            )
            .0
        })
        .collect();
    assert_eq!(labels, ["  1", " 39", "940"]);
    saved.revision = Some("old".into());
    let revision = super::mark_picker_row_label(
        &crate::test_fixtures::CATALOG,
        &saved,
        &label,
        0,
        true,
        false,
        3,
    )
    .0;
    assert_eq!(revision, "@old:940");
}

#[test]
fn single_file_row_label_has_a_three_allocation_ceiling() {
    const ROWS: usize = 32;
    let saved = mark_in("marks.org");
    let label = super::MarkLabel {
        location: String::new(),
        line: "A marked line".into(),
        context: "A parent heading".into(),
        colored: None,
    };
    let ((), allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..ROWS {
            std::hint::black_box(super::mark_picker_row_label(
                &crate::test_fixtures::CATALOG,
                &saved,
                &label,
                80,
                true,
                true,
                3,
            ));
        }
    });
    assert_eq!(allocations, (ROWS * 3) as u64);
}

#[test]
fn filtering_recomputes_the_cached_single_file_number_width() {
    let source: String = (1..=940)
        .map(|line| {
            let marker = if line == 39 { " ONLY" } else { "" };
            format!("Line {line}{marker}\n")
        })
        .collect();
    let path = PathBuf::from("marks.org");
    let mut app = App::new(&source, &path, 80, 24);
    let marks: Vec<Mark> = [1, 39, 940]
        .into_iter()
        .map(|line| app.mark_for_line(line, 0, 0).unwrap())
        .collect();
    app.buffer.install_fresh_marks(marks);
    let nav = Navigation::new(app, None, false, PathBuf::from("marks.org"));
    let document = crate::document::OutlineDocument::org(&source);
    let mut picker = MarkPicker::new(&nav, &document, super::Ring::Buffer);
    picker.wait_for_labels();
    assert_eq!(picker.number_width, 3);
    picker.query = "ONLY".into();
    picker.refresh();
    assert_eq!(picker.matches.len(), 1);
    assert_eq!(picker.number_width, 2);
}

#[test]
fn panel_draw_and_mouse_use_their_explicit_layouts() {
    use super::{Action, Ring};
    use crate::document::OutlineDocument;
    use crate::tui::{App, navigation::Navigation, search_ui, window::CandidateCapacity};
    let source: String = (0..32)
        .map(|i| format!("* Heading {i}\nbody {i}\n"))
        .collect();
    let path = PathBuf::from("panel.org");
    let app = App::new(&source, &path, 54, 30);
    for line in (1..64).step_by(2) {
        app.buffer
            .marks()
            .push(app.mark_for_line(line, 0, 0).unwrap());
    }
    let mut nav = Navigation::new(app, None, false, path);
    let document = OutlineDocument::org(&source);
    let mut picker = Some(Box::new(MarkPicker::new(&nav, &document, Ring::Buffer)));
    picker.as_mut().unwrap().wait_for_labels();
    assert_eq!(
        picker.as_ref().unwrap().matches.len(),
        17,
        "current plus 16 older marks"
    );
    let matches = picker.as_ref().unwrap().matches.clone();
    search_ui::check_presented_panel_mouse(
        CandidateCapacity::HalfFrame,
        |event, screen, layout, empty| {
            let mut active = picker.take().unwrap();
            active.selected = 0;
            active.matches = if empty { Vec::new() } else { matches.clone() };
            picker = Some(match active.handle(event, &mut nav, screen, layout) {
                Action::Keep(active) => active,
                _ => panic!("Mouse keeps the menu open"),
            });
            picker.as_ref().unwrap().selected
        },
    );
    let mut picker = picker.unwrap();
    search_ui::check_resolved_panel_draw(
        CandidateCapacity::HalfFrame,
        |canvas, screen, layout, empty| {
            picker.matches = if empty { Vec::new() } else { matches.clone() };
            picker.draw(canvas, screen, layout).unwrap();
        },
    );
}

#[test]
fn named_endpoints_select_mark_results_and_noop_keeps_pending_accept() {
    use super::{Action, Ring};
    use crate::document::OutlineDocument;
    use crate::tui::search_ui::SearchSelection;
    use crate::tui::{
        App, ScreenSize,
        keymap::{Command, Keymap, Mode, Resolution},
        navigation::Navigation,
        window::{FrameLayout, PanelRequest},
    };
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
    let source: String = (0..8)
        .map(|index| format!("* Heading {index}\nBody {index}\n"))
        .collect();
    let path = PathBuf::from("mark-endpoints.org");
    let app = App::new(&source, &path, 80, 24);
    for line in (2..=16).step_by(2) {
        app.buffer
            .marks()
            .push(app.mark_for_line(line, 0, 0).unwrap());
    }
    let mut nav = Navigation::new(app, None, false, path);
    let document = OutlineDocument::org(&source);
    let screen = ScreenSize {
        width: 80,
        height: 24,
    };
    let layout = FrameLayout::single(
        screen,
        PanelRequest {
            active: true,
            rows: 6,
        },
        6,
    );
    let mut picker = Box::new(MarkPicker::new(&nav, &document, Ring::Buffer));
    picker.wait_for_labels();
    assert!(picker.match_count() > 2);
    picker = match picker.handle_command_in(
        Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
        Some(Command::MenuNext),
        &mut nav,
        screen,
        layout,
        None,
    ) {
        Action::Keep(picker) => picker,
        _ => panic!("resolved selection cancelled the picker"),
    };
    assert_eq!(picker.selected, 1);
    picker = match picker.handle_command_in(
        Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
        None,
        &mut nav,
        screen,
        layout,
        None,
    ) {
        Action::Keep(picker) => picker,
        _ => panic!("unbound enter accepted a mark"),
    };

    let mut keymap = Keymap::document_defaults(crate::test_fixtures::catalog());
    keymap.set_modes(
        &crate::document::mode::ORG_MODE,
        &[Mode::Minibuffer, Mode::MarkSearch],
    );
    let mut press = |picker: Box<MarkPicker>, code| {
        assert_eq!(
            keymap.feed(KeyEvent::new(code, KeyModifiers::NONE)),
            Resolution::Command(if code == KeyCode::Home {
                Command::SelectionStart
            } else {
                Command::SelectionEnd
            })
        );
        let key = KeyEvent::new(code, KeyModifiers::NONE);
        match picker.handle(Event::Key(key), &mut nav, screen, layout) {
            Action::Keep(picker) => picker,
            _ => panic!("mark endpoint closed the picker"),
        }
    };
    picker.selected = picker.match_count() - 1;
    picker = press(picker, KeyCode::Home);
    assert_eq!(picker.selected, 0);
    let last = picker.match_count() - 1;
    picker = press(picker, KeyCode::End);
    assert_eq!(picker.selected, last);
    picker.preview.pending_accept = true;
    picker = press(picker, KeyCode::End);
    assert!(picker.preview.pending_accept);
}

#[test]
fn the_global_ring_can_list_live_generated_buffers() {
    for generated in [crate::mode::LOG_PATH, crate::mode::HELP_PATH] {
        let saved = mark_in(generated);
        assert!(MarkPicker::in_ring(None, &saved), "r lists {generated}");
        // `g m` in that buffer still lists its own marks.
        let key = (saved.path.clone(), None);
        assert!(MarkPicker::in_ring(Some(&key), &saved));
    }
    assert!(MarkPicker::in_ring(None, &mark_in("notes/a.org")));
}

#[test]
fn label_worker_stops_at_cancelled_boundaries() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    };
    for (kind, boundary) in [("marks", 5), ("files", 4), ("read", 2)] {
        let mut pending = super::PendingMarkFiles::new();
        let count = if kind == "marks" { 1 } else { 2 };
        for file in 0..count {
            let path = PathBuf::from(format!("/nonexistent/c848-{file}.rs"));
            let mut group = super::PendingMarkFile::default();
            if kind != "read" {
                group.retained = Some(super::RetainedMarkSource {
                    mode: if kind == "files" {
                        &crate::document::mode::ORG_MODE
                    } else {
                        &pere_lang::modes::RUST_MODE
                    },
                    text: "first\nsecond\nthird\n".into(),
                    show_drawers: false,
                });
            }
            for line in 1..=if kind == "marks" { 2 } else { 1 } {
                let mut mark = mark_in(path.to_str().unwrap());
                mark.mark.source_line = line;
                group.marks.push((line, mark));
            }
            pending.insert((path, None), group);
        }
        let calls = Arc::new(AtomicUsize::new(0));
        let worker_calls = Arc::clone(&calls);
        let (reached_tx, reached_rx) = mpsc::channel();
        let (resume_tx, resume_rx) = mpsc::channel();
        let job = crate::worker::WorkerJob::spawn("cancel mark labels", move |permit| {
            super::load_mark_sources(
                &std::sync::Arc::new(super::super::keymap::registry::Registry::default()),
                permit,
                pending,
                80,
                || {
                    let n = worker_calls.fetch_add(1, Ordering::SeqCst) + 1;
                    if n == boundary {
                        reached_tx.send(()).unwrap();
                        resume_rx.recv().unwrap();
                    }
                    permit.check()
                },
            )
        });
        reached_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        job.cancel();
        resume_tx.send(()).unwrap();
        assert_eq!(
            job.wait_result().err().as_deref(),
            Some("cancelled"),
            "{kind}"
        );
        assert_eq!(calls.load(Ordering::SeqCst), boundary, "{kind}");
    }
}

#[cfg(unix)]
#[test]
fn cancelled_historical_read_returns_cancellation() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    if !crate::test_fixtures::run_isolated(
        "tui::mark_picker::tests::cancelled_historical_read_returns_cancellation",
        |_| {},
    ) {
        return;
    }
    let root = crate::test_fixtures::FixtureDir::new(&[(".git/HEAD", b"")]);
    let marker = root.path().join("git-started");
    root.executable(
        "git",
        format!("#!/bin/sh\n: > '{}'\nexec sleep 30\n", marker.display()).as_bytes(),
    );
    root.prepend_to_path();
    let file = root.path().join("marked.rs");
    let mut mark = mark_in(file.to_str().unwrap());
    mark.revision = Some("HEAD".into());
    let mut pending = super::PendingMarkFiles::new();
    pending
        .entry((file, Some("HEAD".into())))
        .or_default()
        .marks
        .push((0, mark));
    let checks = Arc::new(AtomicUsize::new(0));
    let worker_checks = Arc::clone(&checks);
    let job = crate::worker::WorkerJob::spawn("cancel historical mark", move |permit| {
        super::load_mark_sources(
            &std::sync::Arc::new(super::super::keymap::registry::Registry::default()),
            permit,
            pending,
            80,
            || {
                worker_checks.fetch_add(1, Ordering::SeqCst);
                permit.check()
            },
        )
    });
    crate::test_fixtures::poll_until(|| marker.exists().then_some(()), "git show start");
    job.cancel();
    assert_eq!(job.wait_result().err().as_deref(), Some("cancelled"));
    assert_eq!(checks.load(Ordering::SeqCst), 2);
}

#[test]
fn shared_history_preserves_mark_order_and_annotation_queries() {
    let text = "alpha line\nalpine line\nbeta line\n";
    let fixture = crate::test_fixtures::FixtureDir::new(&[("current.txt", text.as_bytes())]);
    let current = fixture.path().join("current.txt");
    let marks = [
        (current.clone(), 1, 0, None),
        (current.clone(), 2, 0, None),
        (current.clone(), 3, 0, None),
    ];
    let (_, _, mut picker) = external_mark_picker(
        &current,
        text,
        &pere_syntax::prog::FUNDAMENTAL_MODE,
        (100, 30),
        &marks,
        |_| {},
    );
    picker.wait_for_labels();
    for query in [
        "al",
        "alp",
        "alpi",
        "alp",
        "al | beta",
        "!alpha",
        "&current",
    ] {
        let before = picker.matches.len();
        picker.query = query.to_owned();
        picker.refresh();
        if query == "alpi" {
            assert_eq!(picker.filter_history.visits(), before);
        }
        let matcher = crate::search_pattern::Orderless::new(query);
        let expected = (0..picker.candidates.len())
            .rev()
            .filter(|&index| {
                picker.in_scope[index] && picker.eligible[index] == Some(true) && {
                    let label = &picker.labels[index];
                    matcher.matches(crate::search_pattern::Candidate {
                        text: &label.line,
                        annotation: Some(&label.annotation()),
                    })
                }
            })
            .collect::<Vec<_>>();
        assert_eq!(picker.matches, expected, "{query}");
    }
}
