use super::{EchoKind, EntryKind, LOG_LIMIT, Level, LinkEvent, MessageLog};
use super::{LEVEL_KEYWORDS, LOG_CHUNK, LogBuffer, LogEntry, OrgNode, Spacing, write_document};
use crate::mode::Generator;
use crate::org_scan::DuplicateId;
use crate::test_fixtures::REGION_CARD;
use crate::tui::App;
use crate::tui::tests::support as appearance;
use std::path::{Path, PathBuf};

/// `*log*` as the window shows it: its text and the literal spans of
/// its free text.
fn log_app(log: &MessageLog, width: usize, height: usize) -> super::super::App {
    let path = Path::new(super::LOG_PATH);
    let document = crate::document::OutlineDocument::from_projection(
        crate::mode::mode_for(path),
        log.org_source(),
    )
    .unwrap();
    super::super::App::from_document(&document, path, width, height)
}

fn log_navigation(log: &MessageLog, width: usize, height: usize) -> super::super::Navigation {
    let initial = Path::new("initial.org");
    let app = super::super::App::new("* Initial\n", initial, width, height);
    let mut nav = super::super::Navigation::new(app, None, false, initial.to_owned());
    nav.open_generated(
        Path::new(super::LOG_PATH),
        &crate::mode::SessionData::with_log(log),
        width,
        height,
    );
    nav.finish_generated_for_test(width, height);
    nav
}

fn refresh_log(nav: &mut super::super::Navigation, log: &MessageLog) -> bool {
    if !nav.refresh_generated(&crate::mode::SessionData::with_log(log)) {
        return false;
    }
    nav.finish_generated_for_test(nav.app.width, nav.app.height);
    true
}

/// The log's Org text with each `HH:MM:SS.mmm` stamp replaced by `T`.
fn untimed(log: &MessageLog) -> String {
    let source = log.org_source();
    let mut out = String::new();
    for line in source.lines() {
        let line = match line.split_once(' ') {
            Some(("*", rest)) => {
                let (level, rest) = rest.split_once(' ').unwrap();
                let (stamp, rest) = rest.split_once(' ').unwrap();
                assert_eq!(stamp.len(), 12, "stamp {stamp:?}");
                assert_eq!(stamp.as_bytes()[8], b'.');
                format!("* {level} T {rest}")
            }
            _ => line.to_owned(),
        };
        out.push_str(&line);
        out.push('\n');
    }
    out
}

#[test]
fn remembered_render_fallbacks_are_capped_oldest_first() {
    use super::FALLBACK_LIMIT;
    let mut log = MessageLog::default();
    let org = crate::mode::mode_for(Path::new("a.org"));
    let file = |index: usize| PathBuf::from(format!("/srv/notes/{index}.org"));
    for index in 0..FALLBACK_LIMIT + 1 {
        log.push_render_fallback(&file(index), org, None, "timestamp");
    }
    assert_eq!(log.fallbacks.len(), FALLBACK_LIMIT);
    let logged = log.entry_count();
    // A recent one is still reported once only.
    log.push_render_fallback(&file(FALLBACK_LIMIT), org, None, "timestamp");
    assert_eq!(log.entry_count(), logged);
    // The oldest was forgotten, so it is reported again.
    log.push_render_fallback(&file(0), org, None, "timestamp");
    assert_eq!(log.entry_count(), logged + 1);
    assert_eq!(log.fallbacks.len(), FALLBACK_LIMIT);
}

#[test]
fn a_render_fallback_is_logged_once_per_file_and_construct() {
    let mut log = MessageLog::default();
    let plan = Path::new("/srv/notes/plan.org");
    let org = crate::mode::mode_for(plan);
    for _ in 0..3 {
        log.push_render_fallback(plan, org, Some(12), "timestamp");
    }
    log.push_render_fallback(plan, org, Some(3), "drawers shown");
    log.push_render_fallback(Path::new("/srv/notes/b.org"), org, Some(1), "timestamp");
    let text = untimed(&log);
    assert_eq!(log.entry_count(), 3, "{text}");
    assert!(
        text.contains(
            "* PERF T Reference render of [[file:/srv/notes/plan.org::line:12]\
                 [/srv/notes/plan.org]]: timestamp\n"
        ),
        "{text}"
    );
    assert!(
        text.contains("does not cover timestamp (line 12)"),
        "{text}"
    );
}

#[test]
fn a_fallback_is_reported_once_by_the_relayout_that_made_it() {
    let path = Path::new("a.org");
    let mut app = super::super::App::new("* H\na \\alpha b\n", path, 80, 20);
    assert!(app.fallback_unreported, "the first layout fell back");
    assert_eq!(
        app.take_render_fallback(),
        Some(("entity, latex or line break", Some(2)))
    );
    // Idle loop passes find the flag down and look at nothing.
    for _ in 0..3 {
        assert!(!app.fallback_unreported);
        assert_eq!(app.take_render_fallback(), None);
    }
    // A relayout that falls back again reports again.
    app.reflow(60, 20);
    assert_eq!(
        app.take_render_fallback(),
        Some(("entity, latex or line break", Some(2)))
    );
    // One that does not fall back leaves nothing to report.
    let mut app = super::super::App::new("* H\nplain\n", path, 80, 20);
    assert!(!app.fallback_unreported);
    assert_eq!(app.take_render_fallback(), None);
}

#[test]
fn a_whole_render_refusal_is_not_reported() {
    // `*log*` itself falls back (its free text is literal), as a
    // whole-render refusal with no offset: no `*log*` entry follows.
    let mut log = MessageLog::default();
    log.push("Opened a.org".to_owned());
    let app = log_app(&log, 80, 20);
    let refused = app.view.fallback.expect("literal spans refused");
    assert_eq!(refused.what, "literal spans");
    assert_eq!(refused.offset, None);
    assert_eq!(app.render_fallback(), None);
    // A Markdown document is refused whole as well.
    let document = crate::document::OutlineDocument::from_source(
        crate::mode::mode_for(Path::new("a.md")),
        "# Title\n\ntext\n",
        Path::new("a.md"),
    );
    let app = super::super::App::from_document(&document, Path::new("a.md"), 80, 20);
    assert_eq!(
        app.view.fallback.expect("markdown refused").what,
        "markdown"
    );
    assert_eq!(app.render_fallback(), None);
}

#[test]
fn each_link_event_is_logged_with_its_target() {
    use super::LinkEvent;
    let mut log = MessageLog::default();
    let url = "https://example.com/x";
    log.push_link("*Far target", LinkEvent::Follow);
    log.push_link("file:notes.org", LinkEvent::Editor);
    for event in [
        LinkEvent::AskBrowser,
        LinkEvent::Opened,
        LinkEvent::Declined,
        LinkEvent::TimedOut,
        LinkEvent::Failed("No such file".to_owned()),
    ] {
        log.push_link(url, event);
    }
    log.push_link("https://e.com/\u{1b}[31m", LinkEvent::AskBrowser);
    assert_eq!(
        untimed(&log),
        "#+TODO: INFO WARN PERF ERROR | DONE\n\
             * INFO T Following *Far target\n\
             * INFO T Opening file:notes.org externally\n\
             * INFO T Opening https://example.com/x in browser: asking\n\
             * INFO T Opened https://example.com/x in browser\n\
             * INFO T Did not open https://example.com/x: declined\n\
             * INFO T Did not open https://example.com/x: no answer in time\n\
             * ERROR T Browser open failed for https://example.com/x: No such file\n\
             * INFO T Opening https://e.com/?[31m in browser: asking\n"
    );
}

#[test]
fn each_entry_is_its_own_timestamped_heading() {
    let mut log = MessageLog::default();
    log.push("Opened note.org".to_owned());
    for text in [
        "Could not open missing.org",
        "Link failed: missing",
        "Opened error-handling.org",
        "Preview failed for failed.org: binary file",
    ] {
        log.push(text.to_owned());
    }
    log.push_error("Internal error: thread 'pere-x' panicked".to_owned());
    log.push_warning("Project scan timed out; the list is partial".to_owned());
    log.push("Search failed".to_owned());
    log.push("Definition search timed out".to_owned());
    log.push_opened(Path::new("/srv/notes/plan.org"));
    assert_eq!(
        untimed(&log),
        "#+TODO: INFO WARN PERF ERROR | DONE\n\
             * INFO T Opened note.org\n\
             * ERROR T Could not open missing.org\n\
             * ERROR T Link failed: missing\n\
             * INFO T Opened error-handling.org\n\
             * ERROR T Preview failed for failed.org: binary file\n\
             * ERROR T Internal error: thread 'pere-x' panicked\n\
             * WARN T Project scan timed out; the list is partial\n\
             * ERROR T Search failed\n\
             * ERROR T Definition search timed out\n\
             * INFO T Opened [[file:/srv/notes/plan.org][/srv/notes/plan.org]]\n"
    );
    std::assert_matches!(
        log.entries().last().map(|entry| (&entry.kind, entry.level)),
        Some((EntryKind::FileOpened { path }, Level::Info)) if path == Path::new("/srv/notes/plan.org")
    );
}

#[test]
fn details_are_a_body_and_control_characters_are_replaced() {
    let mut log = MessageLog::default();
    log.push_error(
        "worker failed: \x1b]2;PWNED\x07\tat\rline\n* not a heading\n#+end_example\nafter notice"
            .to_owned(),
    );
    log.push_duplicate_id(&DuplicateId {
        summary: String::new(),
        details: String::new(),
        id: "abc".to_owned(),
        root: PathBuf::from("/srv/notes"),
        chosen: PathBuf::from("/srv/notes/a.org"),
        others: vec![PathBuf::from("/srv/notes/sub/b.org")],
    });
    assert_eq!(
        untimed(&log),
        "#+TODO: INFO WARN PERF ERROR | DONE\n\
             * ERROR T worker failed: ?]2;PWNED? at?line\n\
             #+begin_example\n  ,* not a heading\n  ,#+end_example\n  after notice\n#+end_example\n\
             * WARN T Duplicate Org ID \"abc\" in 2 files\n\
             Below /srv/notes:\n\
             - [[file:/srv/notes/a.org::id:abc][a.org]] (opened)\n\
             - [[file:/srv/notes/sub/b.org::id:abc][sub/b.org]]\n"
    );
    for width in [54, 100] {
        let app = log_app(&log, width, 30);
        let text = app
            .rows()
            .iter()
            .map(|row| pere_text::strip_ansi(row))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("#+end_example"), "{text}");
        assert!(!text.contains(",#+end_example"), "{text}");
        let block = text.split('╭').nth(1).unwrap().split('╰').next().unwrap();
        assert!(
            block.contains("#+end_example") && block.contains("after notice"),
            "{text}"
        );
    }
}

#[test]
fn repeated_notices_are_recorded_once_and_the_log_is_bounded() {
    let mut log = MessageLog::default();
    log.note_echo("Opening x.rs…", EchoKind::Logged);
    log.push("Opening x.rs…".to_owned());
    log.note_echo("Opening x.rs…", EchoKind::Logged);
    assert_eq!(log.entries().count(), 1);
    for index in 0..LOG_LIMIT + 5 {
        log.push(format!("Opened {index}.org"));
    }
    assert_eq!(log.entries().count(), LOG_LIMIT);
    assert!(untimed(&log).ends_with("* INFO T Opened 1004.org\n"));
}

#[test]
fn the_loop_echo_step_logs_an_ordinary_echo_and_not_a_hover_echo() {
    let initial = Path::new("initial.org");
    let app = super::super::App::new("* Initial\n", initial, 80, 24);
    let mut nav = super::super::Navigation::new(app, None, false, initial.to_owned());
    let mut log = MessageLog::default();

    nav.app.echo_message = Some(super::Echo::transient("#a".to_owned()));
    log.note_current_echo(None, None, &nav);
    assert_eq!(log.entries().count(), 0, "a hover adds nothing to *log*");

    nav.echo("No child headings".to_owned());
    log.note_current_echo(None, None, &nav);
    log.note_current_echo(None, None, &nav);
    assert_eq!(log.entries().count(), 1, "an ordinary echo is logged once");
    assert!(untimed(&log).contains("No child headings"));
}

#[test]
fn the_log_buffer_has_an_entry_per_heading_with_foldable_details() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let mut log = MessageLog::default();
    log.push_opened(Path::new("/srv/notes/a.org"));
    log.push_error("Worker failed: boom\nat frame one\nat frame two".to_owned());
    log.push_opened(Path::new("/tmp/claude-1000/-home-x/_y_/b*c*.org"));
    let mut app = log_app(&log, 100, 30);
    let rows = |app: &super::super::App| -> Vec<String> {
        app.rows()
            .iter()
            .map(|line| pere_text::strip_ansi(line))
            .collect()
    };
    let shown = rows(&app);
    let bullet = crate::render::with_bullets("{1} ");
    let entry_rows: Vec<&String> = shown
        .iter()
        .filter(|row| row.starts_with(&bullet))
        .collect();
    assert_eq!(entry_rows.len(), 3, "{shown:#?}");
    assert!(
        entry_rows[0].starts_with(&format!("{bullet}INFO "))
            && entry_rows[0].ends_with(" Opened /srv/notes/a.org")
    );
    assert!(
        entry_rows[1].starts_with(&format!("{bullet}ERROR "))
            && entry_rows[1].ends_with(" Worker failed: boom")
    );
    assert!(
        entry_rows[2].ends_with(" Opened /tmp/claude-1000/-home-x/_y_/b*c*.org"),
        "{shown:#?}"
    );
    assert!(shown.iter().any(|row| row.contains("at frame two")));
    assert_eq!(app.outline.len(), 4);
    assert_eq!(app.outline[2].keyword.as_deref(), Some("ERROR"));
    assert_eq!(app.link_hits().len(), 2);
    // Enter on the error entry folds its details away.
    let error = app.outline[2].offset;
    app.jump_to_heading(error).unwrap();
    app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    let folded = rows(&app);
    assert!(
        !folded.iter().any(|row| row.contains("at frame")),
        "{folded:#?}"
    );
    // `n` moves to the next entry.
    app.key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE));
    assert_eq!(
        app.heading_at_cursor().map(|heading| heading.offset),
        Some(app.outline[3].offset)
    );
}

#[test]
fn log_text_shows_as_typed_and_its_urls_stay_links() {
    // Free text is never read as Org: a path, emphasis-like pairs,
    // code, entities, targets and math keep every character, unstyled;
    // a bare URL in it is still a link.
    let mut log = MessageLog::default();
    let path = "/tmp/claude-1000/-home-tavis/x_y_z/-w-/a*b*.org";
    let text = format!(
        "Preview failed for {path}: +a+ *b* =c= ~d~ /e/ `f` \\alpha <<t>> $x$ x_{{1}}, see https://example.com/help"
    );
    log.push(text.clone());
    let app = log_app(&log, 300, 30);
    let row = app
        .rows()
        .iter()
        .position(|line| line.contains("Preview"))
        .unwrap();
    let plain = pere_text::strip_ansi(&app.rows()[row]);
    assert!(plain.ends_with(&text), "{plain:?}");
    let styled = &app.rows()[row];
    for face in [
        crate::faces::BOLD,
        crate::faces::STRIKE_THROUGH,
        crate::faces::ORG_VERBATIM,
        crate::faces::ORG_CODE,
        crate::faces::ORG_TARGET,
        crate::faces::ORG_LATEX_AND_RELATED,
    ] {
        assert!(!styled.contains(face.ansi), "{face:?} in {styled:?}");
    }
    let url = app
        .link_hits()
        .into_iter()
        .find(|hit| hit.target == "https://example.com/help")
        .expect("the URL is a link");
    let shown: String = plain
        .chars()
        .skip(url.start)
        .take(url.end - url.start)
        .collect();
    assert_eq!(shown, "https://example.com/help");
    // The tree shows the entry's text as the view does.
    // Keep the literal title inside a whole-window tree allocation.
    let mut tree_log = MessageLog::default();
    tree_log.push("=c= ~d~ /e/ `f` \\alpha".to_owned());
    let mut app = log_app(&tree_log, 99, 30);
    app.enter_tree();
    let tree = app.tree_cache.as_ref().unwrap();
    assert!(
        tree.lines
            .iter()
            .any(|line| pere_text::strip_ansi(line).contains("=c= ~d~ /e/ `f` \\alpha")),
        "{:?}",
        tree.lines
    );
}

/// Every field `App::carry_window_state` lists as window-owned, set away
/// from its default.
fn set_window_state(app: &mut super::super::App) {
    use super::super::{line_wrap, window};
    app.frame_id = window::FrameId(3);
    app.window_id = window::WindowId::at(2);
    app.source_layout = line_wrap::Defaults {
        style: line_wrap::Style::Off,
    };
    app.link_preview_space = window::LinkPreviewSpace::Below;
    app.link_preview_covered = true;
    app.link_preview_min_columns = 77;
    app.companion_preview = true;
    app.tree_share = window::TreeShare::new(20, 100);
    app.pointer_tree = Some(true);
    app.tree_visible = true;
    app.picker_rows = Some(3);
    app.picker_contents_only = false;
    app.recenter = super::super::RecenterCycle::advanced();
}

fn assert_window_state(app: &super::super::App, what: &str) {
    use super::super::{line_wrap, window};
    assert_eq!(app.frame_id, window::FrameId(3), "{what}: frame_id");
    assert_eq!(app.window_id, window::WindowId::at(2), "{what}: window_id");
    assert_eq!(
        app.source_layout,
        line_wrap::Defaults {
            style: line_wrap::Style::Off
        },
        "{what}: source_layout"
    );
    assert_eq!(
        app.link_preview_space,
        window::LinkPreviewSpace::Below,
        "{what}: link_preview_space"
    );
    assert!(app.link_preview_covered, "{what}: link_preview_covered");
    assert_eq!(app.link_preview_min_columns, 77, "{what}: min_columns");
    assert!(app.companion_preview, "{what}: companion_preview");
    assert_eq!(
        app.tree_share,
        window::TreeShare::new(20, 100),
        "{what}: tree_share"
    );
    assert_eq!(app.pointer_tree, Some(true), "{what}: pointer_tree");
    assert!(app.tree_visible, "{what}: tree_visible");
    assert_eq!(app.picker_rows, Some(3), "{what}: picker_rows");
    assert!(!app.picker_contents_only, "{what}: picker_contents_only");
    assert_ne!(
        app.recenter,
        super::super::RecenterCycle::default(),
        "{what}: recenter"
    );
}

#[test]
fn a_refreshed_generated_view_keeps_every_window_display_setting() {
    // C680: the refresh built a fresh view with default display settings,
    // dropping the tree, the preview placement and the menu rows.
    let mut log = MessageLog::default();
    log.push("Opened a.org".to_owned());
    log.push("Opened a2.org".to_owned());
    log.push("Opened a3.org".to_owned());
    let mut nav = log_navigation(&log, 100, 30);
    set_window_state(&mut nav.app);
    // A shown tree keeps its place: its selected heading survives.
    let mut tree = nav.app.build_tree();
    tree.state.shown = true;
    tree.cursor = 2;
    assert!(tree.offsets.len() > 3);
    let heading = tree.offsets[2];
    nav.app.tree_cache = Some(tree);
    log.push("Opened b.org".to_owned());
    assert!(refresh_log(&mut nav, &log));
    assert_window_state(&nav.app, "refresh_generated_view");
    let tree = nav.app.tree_cache.as_ref().expect("tree carried");
    assert!(tree.state.shown);
    assert_eq!(tree.offsets[tree.cursor], heading);
    assert_eq!(tree.cursor, 2);
    // The in-place link rebuilds use the same method on a fresh view.
    let mut previous = log_app(&log, 100, 30);
    set_window_state(&mut previous);
    let mut next = log_app(&log, 100, 30);
    previous.carry_window_state(&mut next);
    assert_window_state(&next, "carry_window_state");
}

#[test]
fn a_shown_log_follows_new_entries_at_the_tail_and_keeps_folds() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let mut log = MessageLog::default();
    log.push_error("Worker failed: boom\nat frame one".to_owned());
    log.push("Opened a.org".to_owned());
    let mut nav = log_navigation(&log, 100, 30);
    nav.app.show_tail();
    // Fold the first entry, then return point to the tail.
    nav.app.jump_to_heading(nav.app.outline[1].offset).unwrap();
    nav.app
        .key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    nav.app.show_tail();
    log.push("Opened b.org".to_owned());
    assert!(refresh_log(&mut nav, &log));
    let last = nav.app.rows()[nav.app.cursor].clone();
    assert!(
        pere_text::strip_ansi(&last).ends_with("Opened b.org"),
        "{last:?}"
    );
    assert!(
        !nav.app
            .rows()
            .iter()
            .any(|line| line.contains("at frame one"))
    );
    // Point elsewhere stays on its row.
    nav.app.jump_to_heading(nav.app.outline[2].offset).unwrap();
    let cursor = nav.app.cursor;
    log.push("Opened c.org".to_owned());
    assert!(refresh_log(&mut nav, &log));
    assert_eq!(nav.app.cursor, cursor);
    assert_eq!(nav.app.outline.len(), 5);
    // The current line, once shown, stays drawn across refreshes.
    let highlighted = |app: &mut super::super::App| {
        let mut frame = super::super::Canvas::new(200, 60);
        app.draw(&mut frame).unwrap();
        appearance::has_background(&frame, crate::faces::SELECTED_LINE.bg.unwrap())
    };
    highlighted(&mut nav.app); // The first frame records where point starts.
    nav.app.jump_to_heading(nav.app.outline[1].offset).unwrap();
    assert!(highlighted(&mut nav.app));
    log.push("Opened c2.org".to_owned());
    assert!(refresh_log(&mut nav, &log));
    assert!(highlighted(&mut nav.app));
    // A search in the log defers the refresh.
    nav.app
        .key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
    log.push("Opened d.org".to_owned());
    assert!(!refresh_log(&mut nav, &log));
}

#[test]
fn a_frame_outlier_is_a_perf_heading_with_phases_and_context() {
    use super::super::frame_timing::{FrameContext, FrameReport, Phases, Trigger, report_path};
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use std::time::Duration;
    let mut log = MessageLog::default();
    log.push("Opened a.org".to_owned());
    log.push_frame(FrameReport {
        wait: None,
        work: None,
        trigger: Trigger::Key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE)),
        budget: Duration::from_millis(8),
        total: Duration::from_micros(12_340),
        phases: Phases {
            input: Duration::from_millis(2),
            canvas: Duration::from_micros(10_340),
            ..Phases::default()
        },
        context: FrameContext {
            view: "core/org-mode".to_owned(),
            file: report_path(PathBuf::from("/srv/a.org"), Some(40)),
            window: "100x30".to_owned(),
            rows_written: 28,
            bytes_written: 4096,
            held: None,
        },
    });
    // A notice already shown is not repeated after the report.
    log.note_echo("Opened a.org", EchoKind::Logged);
    assert_eq!(
        untimed(&log),
        "#+TODO: INFO WARN PERF ERROR | DONE\n\
             * INFO T Opened a.org\n\
             * PERF T 12.3 ms over 8.0 ms: key j in core/org-mode a.org\n\
             | phase | time |\n|-\n| input | 2.0 ms |\n| canvas | 10.3 ms |\n\
             ** Context\n\
             - view: core/org-mode\n\
             - file: [[file:/srv/a.org::line:40][/srv/a.org]]\n\
             - window: 100x30\n\
             - rows written: 28\n\
             - bytes written: 4096\n\
             - held: none\n"
    );
    let app = log_app(&log, 100, 30);
    assert_eq!(app.outline.len(), 4);
    assert_eq!(app.outline[2].keyword.as_deref(), Some("PERF"));
}

#[test]
fn resolved_opening_links_to_its_file_and_line() {
    let mut log = MessageLog::default();
    log.push_link("file:sub/b.org", LinkEvent::Follow);
    log.push("Opening file:sub/b.org…".to_owned());
    log.push_opening(Path::new("/srv/notes/sub/b.org"), Some(7));
    log.push_opening(Path::new("/srv/notes/sub/c.org"), None);
    assert_eq!(
        untimed(&log),
        "#+TODO: INFO WARN PERF ERROR | DONE\n\
             * INFO T Following file:sub/b.org\n\
             * INFO T Opening file:sub/b.org…\n\
             * INFO T Opening [[file:/srv/notes/sub/b.org::line:7][/srv/notes/sub/b.org]]…\n\
             * INFO T Opening [[file:/srv/notes/sub/c.org][/srv/notes/sub/c.org]]…\n"
    );
}

#[test]
fn immutable_log_ring_wraps_with_bounded_copies_and_no_payload_clone() {
    let mut log = MessageLog::default();
    for index in 0..LOG_LIMIT {
        log.push_entry(
            Level::Info,
            EntryKind::Notice {
                text: format!("old {index} {}", "x".repeat(1024)),
            },
        );
    }
    let (_, capture_allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..100 {
            let snapshot = std::hint::black_box(log.entries.clone());
            for entry in snapshot.iter() {
                std::hint::black_box(entry);
            }
        }
    });
    assert_eq!(capture_allocations, 0);
    let retained = log.entries.clone();
    let old_pointer = retained.iter().nth(1).unwrap() as *const LogEntry;
    let next = "new immutable message".to_owned();
    let (_, mutation_allocations) = crate::alloc_count::count_allocations(|| {
        log.push_entry(Level::Info, EntryKind::Notice { text: next });
    });
    assert!(
        mutation_allocations <= 3,
        "{mutation_allocations}: one root, one chunk and one entry"
    );
    assert_eq!(log.entries.len(), LOG_LIMIT);
    assert_eq!(retained.len(), LOG_LIMIT);
    assert_eq!(
        log.entries.iter().next().unwrap() as *const LogEntry,
        old_pointer
    );
    std::assert_matches!(&retained.iter().next().unwrap().kind, EntryKind::Notice { text } if text.starts_with("old 0 ")
    );
    std::assert_matches!(&log.entries.iter().last().unwrap().kind, EntryKind::Notice { text } if text == "new immutable message"
    );
    for index in 0..LOG_LIMIT * 2 {
        log.push_entry(
            Level::Info,
            EntryKind::Notice {
                text: format!("wrapped {index}"),
            },
        );
    }
    assert_eq!(log.entries.len(), LOG_LIMIT);
    std::assert_matches!(&retained.iter().last().unwrap().kind, EntryKind::Notice { text } if text.starts_with("old 999 ")
    );
    assert_eq!(retained.0.chunks.len(), LOG_LIMIT.div_ceil(LOG_CHUNK));
    assert!(
        retained
            .0
            .chunks
            .iter()
            .flatten()
            .all(|chunk| chunk.slots.len() == LOG_CHUNK)
    );
}

#[test]
fn worker_log_serialization_preserves_frozen_bytes_dates_and_literals() {
    let mut log = MessageLog::default();
    for entries in [0, LOG_LIMIT, LOG_LIMIT + 37] {
        while log.generation() < entries as u64 {
            log.push_entry(
                Level::Info,
                EntryKind::Notice {
                    text: format!("* literal entry {}\n[[not-a-link]]", log.generation()),
                },
            );
        }
        let expected = write_document(
            LEVEL_KEYWORDS,
            log.entries.iter().map(OrgNode::from),
            log.entries.len() * 80,
            Spacing::Compact,
        );
        let actual = LogBuffer
            .request(&crate::mode::SessionData::with_log(&log))
            .prepare_for_test();
        assert_eq!(actual.projection.text, expected.text);
        assert_eq!(
            actual.projection.literal_view().iter().collect::<Vec<_>>(),
            expected.literal_view().iter().collect::<Vec<_>>()
        );
        assert!(actual.navigation.is_none());
    }
}

#[test]
fn c1438_whole_card_fallback_keeps_the_physical_line_number() {
    let source = REGION_CARD.replace("First paragraph.", "First paragraph. \\alpha");
    let expected_line = source[..source.find("\\alpha").unwrap()]
        .bytes()
        .filter(|byte| *byte == b'\n')
        .count()
        + 1;
    let mut app = App::new(&source, Path::new("notes/C9001/index.org"), 100, 30);
    assert!(app.buffer.prepared_document().body_range().start > 0);
    assert_eq!(
        app.take_render_fallback(),
        Some(("entity, latex or line break", Some(expected_line)))
    );
}
