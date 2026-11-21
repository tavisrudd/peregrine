//! Footer ownership, message fitting, notice faces and clearing.

use super::support::text_frame as frame_of;
use super::support::{ModelineFixture, app};
use crate::glyph_width::visible_width;
use crate::tui::{
    App, Canvas, EchoKind, FileLink, SourceView, buffer::EchoOwner, canvas, message_log::Echo,
    navigation::Navigation,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use std::time::{Duration, Instant};

#[test]
fn which_key_uses_minibuffer_below_modeline() {
    let mut frame = frame_of(&["header", "modeline"], 20, 3);
    crate::tui::draw_echo_area(&mut frame, Some("x → f files"), Some("echo"), None);
    assert!(frame.row_text(1).contains("modeline"));
    assert!(frame.row_text(2).contains("x → f files"));
}

#[test]
fn idle_echo_area_remains_below_modeline() {
    let mut frame = frame_of(&["header", "modeline"], 20, 3);
    crate::tui::draw_echo_area(&mut frame, None, None, None);
    assert!(frame.row_text(1).contains("modeline"));
    assert!(!frame.row_text(2).contains("modeline"));
    // The empty minibuffer is on the terminal's default background.
    assert!(
        frame
            .row(2)
            .iter()
            .all(|cell| cell.bg == canvas::DEFAULT_COLOR)
    );
}

#[test]
fn echo_row_has_no_background_but_the_landing_pulse_shows() {
    let mut frame = frame_of(&["header", "modeline"], 30, 3);
    crate::tui::draw_echo_area(&mut frame, None, Some("Opened note.org"), None);
    assert!(
        frame
            .row(2)
            .iter()
            .all(|cell| cell.bg == canvas::DEFAULT_COLOR)
    );
    let pulse = crate::tui::LinkPulse::new(0, "note.org".to_owned());
    crate::tui::draw_echo_area(&mut frame, None, Some("Opened note.org"), Some(&pulse));
    let row = frame.row(2);
    assert_eq!(
        pere_text::strip_ansi(&frame.row_text(2)).trim_end(),
        "Opened note.org"
    );
    assert!(row[..7].iter().all(|cell| cell.bg == canvas::DEFAULT_COLOR));
    assert!(
        row[7..15]
            .iter()
            .all(|cell| cell.bg != canvas::DEFAULT_COLOR)
    );
    assert!(
        row[15..]
            .iter()
            .all(|cell| cell.bg == canvas::DEFAULT_COLOR)
    );
}

#[test]
fn search_candidates_reserve_the_last_row_for_echo() {
    let mut app = app();
    app.start_outline_search();
    let layout = app.frame_layout();
    let panel = layout.frame_panel().candidates;
    assert!(panel.y + panel.height <= layout.echo.y);
    let mut frame = frame_of(&["header"], 40, 24);
    frame.text(23, 0, "stale candidate", 40);
    crate::tui::draw_echo_area(&mut frame, None, Some("echo stays last"), None);
    assert!(frame.row_text(23).contains("echo stays last"));
    assert!(!frame.row_text(23).contains("stale candidate"));
}

#[test]
fn modeline_filename_hit_excludes_padding_and_echo() {
    let fixture = ModelineFixture {
        path: "notes/C1222/index.org",
    };
    assert!(crate::tui::modeline_filename_hit(&fixture, 40, 18, 3, 18));
    assert!(!crate::tui::modeline_filename_hit(&fixture, 40, 18, 30, 18));
    assert!(!crate::tui::modeline_filename_hit(&fixture, 40, 19, 3, 18));
}

#[test]
fn modeline_filename_hits_follow_the_painted_shared_row() {
    use crate::test_fixtures::FixtureDir;
    use crate::tui::ScreenSize;
    use crate::tui::window::{
        self, BodyMinimum, FrameId, LayoutRequest, MouseTarget, PanelSpace, ResponsivePolicy,
    };

    fn check(
        buffer: &impl crate::tui::ModelineData,
        frame: &Canvas,
        layout: window::FrameLayout,
        require_beside_delta: bool,
        require_padding: bool,
    ) {
        let rect = layout.rects.modeline;
        let expected = format!(
            "{}{}",
            " ".repeat(rect.x),
            pere_text::strip_ansi(&crate::tui::modeline(buffer, rect.width))
        );
        assert_eq!(frame.row_text(rect.y).trim_end(), expected.trim_end());
        let row = rect.y - layout.rects.total.y;
        let span = (0..rect.width)
            .take_while(|column| {
                crate::tui::modeline_filename_hit(buffer, rect.width, row, *column, row)
            })
            .count();
        assert!(span > 0);
        if require_beside_delta {
            assert!(
                span > layout.rects.total.width,
                "long painted label must exercise the miss"
            );
        }
        if require_padding {
            assert!(span < rect.width - 1);
            assert!(
                expected.contains('('),
                "short modeline must expose mode-name cells"
            );
        }
        let click = |column: usize, absolute_row: usize| MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: (rect.x + column) as u16,
            row: absolute_row as u16,
            modifiers: KeyModifiers::NONE,
        };
        for column in [0, span - 1] {
            let routed = layout.route_mouse(click(column, rect.y)).unwrap();
            assert_eq!(routed.target, layout.leaf_target());
            assert_eq!(routed.event.column as usize, column);
            assert!(crate::tui::modeline_filename_hit(
                buffer,
                rect.width,
                routed.event.row as usize,
                routed.event.column as usize,
                row,
            ));
        }
        if layout.companion.is_some() && span > layout.rects.total.width {
            // This is a painted filename cell beyond the old fitted hit span,
            // not merely a column beyond the contents rectangle.
            let old_span = (0..rect.width)
                .take_while(|column| {
                    crate::tui::modeline_filename_hit(
                        buffer,
                        layout.rects.total.width,
                        row,
                        *column,
                        row,
                    )
                })
                .count();
            assert!(old_span < span);
            let routed = layout.route_mouse(click(span - 1, rect.y)).unwrap();
            assert!(!crate::tui::modeline_filename_hit(
                buffer,
                layout.rects.total.width,
                routed.event.row as usize,
                routed.event.column as usize,
                row,
            ));
        }
        for column in span..rect.width {
            assert!(!crate::tui::modeline_filename_hit(
                buffer, rect.width, row, column, row
            ));
        }
        let echo = layout.route_mouse(click(0, layout.echo.y)).unwrap();
        assert_eq!(echo.target, MouseTarget::Frame(layout.frame));
        assert!(!crate::tui::modeline_filename_hit(
            buffer,
            rect.width,
            echo.event.row as usize,
            echo.event.column as usize,
            row,
        ));
        if layout.panel.prompt.height > 0 {
            let prompt = layout.route_mouse(click(0, layout.panel.prompt.y)).unwrap();
            assert_eq!(prompt.target, MouseTarget::Frame(layout.frame));
            assert!(!crate::tui::modeline_filename_hit(
                buffer,
                rect.width,
                prompt.event.row as usize,
                prompt.event.column as usize,
                row,
            ));
        }
        if let Some(tree) = layout.companion {
            let other = layout.route_mouse(click(0, tree.header.y)).unwrap();
            assert_eq!(other.target, MouseTarget::Companion(layout.window));
            assert_ne!(other.target, MouseTarget::Window(layout.window));
        }
        if let Some(divider) = layout.divider {
            assert!(
                layout
                    .route_mouse(MouseEvent {
                        column: divider.x as u16,
                        row: divider.y as u16,
                        ..click(0, rect.y)
                    })
                    .is_none()
            );
        }
    }

    let long = "界-long-modeline-filename-with-many-distinct-visible-cells-abcdefghijklmnopqrstuvwxyz-0123456789";
    let directory = FixtureDir::new(&[
        (&format!("{long}.org"), b"* Heading\nBody\n"),
        (&format!("{long}.rs"), b"fn main() {}\n"),
        ("short.org", b"* Heading\nBody\n"),
        ("short.rs", b"fn main() {}\n"),
    ]);
    for (width, companion, tree, shifted, panel) in [
        (100, false, false, false, false),
        (100, true, false, false, false),
        (54, false, false, false, false),
        (54, true, true, false, false),
        (100, true, false, true, false),
        (100, false, false, false, true),
    ] {
        for basename in [long, "short"] {
            for extension in ["org", "rs"] {
                let path = directory.path().join(format!("{basename}.{extension}"));
                let mut request = LayoutRequest::for_screen(
                    ScreenSize { width, height: 30 },
                    PanelSpace::exact(panel, if panel { 3 } else { 0 }),
                    BodyMinimum(usize::from(extension == "org")),
                    companion,
                );
                request.frame = FrameId(3);
                if shifted {
                    request.surface.x = 7;
                    request.surface.y = 3;
                }
                let layout = ResponsivePolicy::resolve(request.focused(tree));
                let mut frame = Canvas::new(width + 7, 33);
                if extension == "org" {
                    let mut app = App::new("* Heading\nBody\n", &path, width, 30);
                    app.draw_in(&mut frame, layout).unwrap();
                    check(
                        &app,
                        &frame,
                        layout,
                        basename == long && layout.companion.is_some(),
                        basename == "short" && width == 100,
                    );
                } else {
                    let mut view = crate::tui::SourceView::open(
                        &crate::tui::FileLink {
                            path,
                            revision: None,
                            line: None,
                            search: None,
                            column: None,
                        },
                        width,
                        30,
                    )
                    .unwrap();
                    view.draw_in(&mut frame, layout, std::time::Instant::now())
                        .unwrap();
                    check(
                        &view,
                        &frame,
                        layout,
                        basename == long && layout.companion.is_some(),
                        basename == "short" && width == 100,
                    );
                }
            }
        }
    }
}

#[test]
fn echo_places_mtime_at_right_when_it_fits() {
    let line =
        crate::tui::echo_with_right(Some("Opened note.org"), Some("09-27 14:20"), 40).unwrap();
    assert_eq!(visible_width(&line), 39);
    assert!(line.starts_with("Opened note.org"));
    assert!(line.ends_with("09-27 14:20"));
}

#[test]
fn a_long_echo_message_keeps_its_reason_and_the_path_tail_at_phone_width() {
    let message =
        "Link failed: /home/user/notes/C28/a-very-long-directory-name/report--echo.org: not found";
    let line = crate::tui::echo_with_right(Some(message), None, 54).unwrap();
    assert!(visible_width(&line) <= 53, "{line}");
    assert!(line.starts_with("Link failed: /home/"), "{line}");
    assert!(line.contains('…'), "{line}");
    assert!(line.ends_with("report--echo.org: not found"), "{line}");
    // The path cannot give up enough: the middle of the message goes,
    // keeping the start and the reason at the end.
    let message = "Link failed: path '/home/user/notes/a-very-long-directory-name/report--echo.org' does not exist in 'abc1234'";
    let line = crate::tui::echo_with_right(Some(message), None, 54).unwrap();
    assert_eq!(visible_width(&line), 53, "{line}");
    assert!(line.starts_with("Link failed: path"), "{line}");
    assert!(line.contains('…'), "{line}");
    assert!(line.ends_with("does not exist in 'abc1234'"), "{line}");
    // A message that fits is left alone, even at the last column.
    let fits = "x".repeat(53);
    assert_eq!(
        crate::tui::echo_with_right(Some(&fits), None, 54).unwrap(),
        fits
    );
    let one_over = "x".repeat(54);
    let cut = crate::tui::echo_with_right(Some(&one_over), None, 54).unwrap();
    assert_eq!(visible_width(&cut), 53);
    assert!(cut.ends_with('…'));
}

#[test]
fn the_elision_measures_columns_and_picks_the_longest_path_word() {
    let mut out = String::new();
    crate::tui::push_elided(
        &mut out,
        "see a/b and /home/名前/ディレクトリ/ファイル/final.org now",
        34,
    );
    assert!(visible_width(&out) <= 34, "{out}");
    assert!(out.starts_with("see a/b and /h"), "{out}");
    assert!(out.ends_with("final.org now"), "{out}");
    assert!(out.contains('…'));
    // No path word: the end is cut with an ellipsis.
    out.clear();
    crate::tui::push_elided(&mut out, "a very long message without paths", 12);
    assert_eq!(out, "a very long…");
}

#[test]
fn a_long_duplicate_id_summary_keeps_the_count_and_the_file_name() {
    let message =
        "Duplicate ID in 3 files; opened some/deeply/nested/directory/tree/target-note.org";
    let line = crate::tui::echo_with_right(Some(message), None, 54).unwrap();
    assert!(visible_width(&line) <= 53, "{line}");
    assert!(
        line.starts_with("Duplicate ID in 3 files; opened some/"),
        "{line}"
    );
    assert!(line.ends_with("target-note.org"), "{line}");
}

#[test]
fn the_echo_pulse_covers_the_message_and_not_the_file_time() {
    let mut frame = frame_of(&["header", "modeline"], 40, 3);
    let line = crate::tui::echo_with_right(Some("No outline"), Some("09-27 14:20"), 40).unwrap();
    let pulse = crate::tui::LinkPulse::echo("No outline");
    crate::tui::draw_echo_area(&mut frame, None, Some(&line), Some(&pulse));
    let row = frame.row(2);
    assert!(
        row[..10]
            .iter()
            .all(|cell| cell.bg != canvas::DEFAULT_COLOR)
    );
    assert!(
        row[10..]
            .iter()
            .all(|cell| cell.bg == canvas::DEFAULT_COLOR)
    );
}

#[test]
fn the_file_time_fades_on_its_own_clock_and_a_longer_message_shows_alone() {
    let started = Instant::now();
    let notice = crate::tui::PositionNotice {
        label: "09-27 14:20".to_owned(),
        since: started,
        fade: crate::tui::NoticeFade::Mtime,
    };
    let mut shown = String::new();
    assert!(notice.render_into(started + Duration::from_millis(1700), &mut shown));
    assert!(!notice.render_into(started + Duration::from_millis(1900), &mut shown));
    // Once the time is gone the row is the message alone.
    let line = crate::tui::echo_with_right(Some("No outline for this file"), None, 60).unwrap();
    assert_eq!(line, "No outline for this file");
}

#[test]
fn commands_clear_the_buffer_echo_but_motion_and_releases_keep_it() {
    use crossterm::event::{Event, KeyEventKind};
    let key = |code, modifiers| Event::Key(KeyEvent::new(code, modifiers));
    let mouse = |kind| {
        Event::Mouse(MouseEvent {
            kind,
            column: 0,
            row: 0,
            modifiers: KeyModifiers::NONE,
        })
    };
    // Movement, `b` (mark ring) and `q` (back) in every view.
    for input in [
        key(KeyCode::Char('j'), KeyModifiers::NONE),
        key(KeyCode::Down, KeyModifiers::NONE),
        key(KeyCode::Char('b'), KeyModifiers::NONE),
        key(KeyCode::Char('q'), KeyModifiers::NONE),
        mouse(MouseEventKind::ScrollDown),
        mouse(MouseEventKind::Down(MouseButton::Left)),
    ] {
        assert!(crate::tui::clears_buffer_echo(&input), "{input:?}");
    }
    let mut release = KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE);
    release.kind = KeyEventKind::Release;
    for input in [
        key(KeyCode::Char('l'), KeyModifiers::CONTROL),
        Event::Key(release),
        mouse(MouseEventKind::Moved),
        mouse(MouseEventKind::Up(MouseButton::Left)),
    ] {
        assert!(!crate::tui::clears_buffer_echo(&input), "{input:?}");
    }

    // A source view's message goes with the next command.
    let path = std::env::temp_dir().join(format!("pere-echo-clear-{}.rs", std::process::id()));
    std::fs::write(&path, "fn first() {}\nfn second() {}\n").unwrap();
    let link = crate::tui::FileLink {
        path: path.clone(),
        revision: None,
        line: None,
        search: Some("symbol:no/such".to_owned()),
        column: None,
    };
    let view = SourceView::open(&link, 80, 24).unwrap();
    assert_eq!(
        view.echo_message(),
        Some("source symbol \"no/such\" not found")
    );
    let app = App::new("", &path, 80, 24);
    let mut nav = Navigation::new(app, None, false, path.clone());
    nav.echo("document notice".to_owned());
    assert_eq!(
        nav.app.echo_message.as_ref().unwrap().kind(),
        EchoKind::Logged
    );
    nav.clear_echo();
    assert!(nav.app.echo_message.is_none());
    nav.echo("document notice".to_owned());
    nav.source_view = Some(view);
    nav.echo("source notice".to_owned());
    assert_eq!(
        nav.source_view.as_ref().unwrap().echo(),
        Some(("source notice", EchoKind::Logged))
    );
    assert_eq!(nav.app.echo_message.as_deref(), Some("document notice"));
    nav.clear_echo();
    assert_eq!(nav.source_view.as_ref().unwrap().echo_message(), None);
    assert_eq!(nav.app.echo_message.as_deref(), Some("document notice"));
    let mut view = nav.source_view.take().unwrap();
    EchoOwner::set_echo(&mut view, Some("again".to_owned().into()));
    let input = key(KeyCode::Char('j'), KeyModifiers::NONE);
    if crate::tui::clears_buffer_echo(&input) {
        EchoOwner::set_echo(&mut view, None);
    }
    assert_eq!(view.echo_message(), None);
    let _ = std::fs::remove_file(&path);
}

#[test]
fn selected_source_without_echo_falls_back_to_document_for_frame_and_log() {
    use crate::tui::frame_echo::OverlayEcho;
    use crate::tui::message_log::MessageLog;

    let path = std::env::temp_dir().join(format!("pere-echo-fallback-{}.rs", std::process::id()));
    std::fs::write(&path, "fn example() {}\n").unwrap();
    let link = FileLink {
        path: path.clone(),
        revision: None,
        line: None,
        search: None,
        column: None,
    };
    let view = SourceView::open(&link, 80, 24).unwrap();
    let mut nav = Navigation::new(App::new("", &path, 80, 24), None, false, path.clone());
    nav.app.echo_message = Some("document fallback".to_owned().into());
    nav.source_view = Some(view);
    let now = Instant::now();
    let mut frame_echo = composed_echo(now);
    frame_echo.notice = None;
    frame_echo.position_notice = None;
    let mut frame = Canvas::new(80, 3);
    let rect = canvas::Rect {
        x: 0,
        y: 2,
        width: 80,
        height: 1,
    };
    let mut sources = ordinary_echo_sources();
    sources.overlay = OverlayEcho::Ordinary;
    sources.other_hover = None;
    sources.buffer_echo = nav.echo_message().map(|(text, _)| text);
    frame_echo.paint(&mut frame, rect, now, sources, empty_prompt());
    assert_eq!(frame.row_text(2).trim_end(), "document fallback");
    let mut log = MessageLog::default();
    log.note_current_echo(None, None, &nav);
    assert_eq!(log.entries().count(), 1);
    assert!(log.org_source().contains("document fallback"));
    nav.selected_view_mut()
        .set_echo(Some(Echo::transient("hover".into())));
    assert_eq!(nav.echo_message(), Some(("hover", EchoKind::Transient)));
    log.note_current_echo(None, None, &nav);
    assert_eq!(log.entries().count(), 1);
    nav.echo("source notice".into());
    assert_eq!(
        nav.echo_message(),
        Some(("source notice", EchoKind::Logged))
    );
    log.note_current_echo(None, None, &nav);
    assert_eq!(log.entries().count(), 2);
    std::fs::remove_file(path).unwrap();
}

fn composed_echo(now: Instant) -> crate::tui::frame_echo::FrameEcho {
    crate::tui::frame_echo::FrameEcho {
        test_clock: Default::default(),
        last_path: None,
        notice: Some(("frame notice".into(), Some(now + Duration::from_secs(2)))),
        pulse: None,
        last_position_key: None,
        position_notice: Some(crate::tui::PositionNotice {
            label: "position".into(),
            since: now,
            fade: crate::tui::NoticeFade::Position,
        }),
        last_position_phase: 0,
        mtime_notice: None,
        last_mtime_phase: 0,
        position: String::with_capacity(256),
        position_label: String::new(),
        mtime: String::with_capacity(256),
        line: String::with_capacity(256),
    }
}

fn ordinary_echo_sources() -> crate::tui::frame_echo::EchoSources<'static> {
    crate::tui::frame_echo::EchoSources {
        overlay: crate::tui::frame_echo::OverlayEcho::Ordinary,
        other_hover: Some("parked hover"),
        buffer_echo: Some("source echo"),
        point_information: Some(crate::tui::frame_echo::Text::plain("let index: usize")),
        overlay_menu_active: false,
    }
}

fn empty_prompt() -> crate::tui::frame_echo::PromptDisplay<'static> {
    crate::tui::frame_echo::PromptDisplay {
        prompt: None,
        fallback_notice: None,
        prefix_footer: None,
    }
}

#[test]
fn composed_frame_echo_preserves_overlay_and_view_priority() {
    use crate::tui::frame_echo::OverlayEcho;
    let now = Instant::now();
    let mut echo = composed_echo(now);
    let mut frame = Canvas::new(100, 3);
    let rect = canvas::Rect {
        x: 0,
        y: 2,
        width: 100,
        height: 1,
    };
    let mut sources = ordinary_echo_sources();
    for expected in [
        "frame notice",
        "parked hover",
        "source echo",
        "document echo",
        "let index: usize",
        "position",
    ] {
        echo.paint(&mut frame, rect, now, sources, empty_prompt());
        assert_eq!(frame.row_text(2).trim_end(), expected);
        match expected {
            "frame notice" => echo.notice = None,
            "parked hover" => sources.other_hover = None,
            "source echo" => sources.buffer_echo = Some("document echo"),
            "document echo" => sources.buffer_echo = None,
            "let index: usize" => sources.point_information = None,
            _ => {}
        }
    }
    echo.notice = Some(("fallback frame notice".into(), None));
    for (overlay, expected) in [
        (OverlayEcho::Exclusive(Some("picker error")), "picker error"),
        (OverlayEcho::Exclusive(None), "fallback frame notice"),
    ] {
        sources.overlay = overlay;
        echo.paint(&mut frame, rect, now, sources, empty_prompt());
        assert_eq!(frame.row_text(2).trim_end(), expected);
    }

    // Every picker uses the same frame echo row for buffer-owned messages.
    // Its own error and frame notices retain precedence.
    echo.notice = None;
    sources.buffer_echo = Some("No match");
    for width in [100, 54] {
        let mut frame = Canvas::new(width, 3);
        let rect = canvas::Rect {
            x: 0,
            y: 2,
            width,
            height: 1,
        };
        sources.overlay = OverlayEcho::Picker(None);
        echo.paint(&mut frame, rect, now, sources, empty_prompt());
        assert!(frame.row_text(2).contains("No match"));
        sources.buffer_echo = Some("No match");
        echo.paint(&mut frame, rect, now, sources, empty_prompt());
        assert!(frame.row_text(2).contains("No match"));
        sources.buffer_echo = Some("No match");
        sources.overlay = OverlayEcho::Picker(Some("picker error"));
        echo.paint(&mut frame, rect, now, sources, empty_prompt());
        assert!(frame.row_text(2).contains("picker error"));
    }
}

#[test]
fn point_information_fits_the_phone_echo_row_as_unicode_text() {
    use crate::tui::frame_echo::{EchoSources, OverlayEcho};

    let now = Instant::now();
    let mut echo = composed_echo(now);
    echo.notice = None;
    echo.position_notice = None;
    let sources = EchoSources {
        overlay: OverlayEcho::Ordinary,
        other_hover: None,
        buffer_echo: None,
        point_information: Some(crate::tui::frame_echo::Text::plain(
            "let café: Result<λ, Error> = compute_value(); with additional details",
        )),
        overlay_menu_active: false,
    };
    let mut frame = Canvas::new(54, 3);
    let rect = canvas::Rect {
        x: 0,
        y: 2,
        width: 54,
        height: 1,
    };

    echo.paint(&mut frame, rect, now, sources, empty_prompt());

    let row = pere_text::strip_ansi(&frame.row_text(2));
    let visible = row.trim_end();
    assert!(visible.starts_with("let café: Result<λ, Error>"));
    assert!(
        visible.ends_with('…'),
        "the long signature is elided: {visible:?}"
    );
    assert!(unicode_width::UnicodeWidthStr::width(visible) <= 54);
}

#[test]
fn point_information_yields_to_query_prefix_and_exclusive_overlay() {
    use crate::faces;
    use crate::tui::frame_echo::OverlayEcho;

    let now = Instant::now();
    let mut echo = composed_echo(now);
    echo.notice = None;
    echo.position_notice = None;
    let mut sources = ordinary_echo_sources();
    sources.other_hover = None;
    sources.buffer_echo = None;
    let mut frame = Canvas::new(54, 3);
    let rect = canvas::Rect {
        x: 0,
        y: 2,
        width: 54,
        height: 1,
    };

    let mut prompt = empty_prompt();
    prompt.prompt = Some(crate::tui::window::MinibufferPrompt {
        label: "Find: ",
        query: "café",
        cursor_byte: "café".len(),
        label_face: faces::DIRECTORY_SEARCH_PROMPT,
        suppressed_attrs: 0,
    });
    echo.paint(&mut frame, rect, now, sources, prompt);
    let row = pere_text::strip_ansi(&frame.row_text(2));
    assert!(row.contains("Find: café"));
    assert!(!row.contains("let index: usize"));

    prompt.prompt = None;
    prompt.prefix_footer = Some("C-x (1 of 2) [C-h help]");
    echo.paint(&mut frame, rect, now, sources, prompt);
    let row = pere_text::strip_ansi(&frame.row_text(2));
    assert!(row.contains("C-x (1 of 2)"));
    assert!(!row.contains("let index: usize"));

    prompt.prefix_footer = None;
    sources.overlay = OverlayEcho::Exclusive(Some("picker message"));
    echo.paint(&mut frame, rect, now, sources, prompt);
    let row = pere_text::strip_ansi(&frame.row_text(2));
    assert!(row.contains("picker message"));
    assert!(!row.contains("let index: usize"));
}

#[test]
fn prefix_and_query_hide_echo_pulse_without_resetting_its_owner() {
    use crate::faces;
    use crate::tui::frame_echo::OverlayEcho;
    let mut echo = composed_echo(Instant::now());
    echo.pulse = Some(crate::tui::LinkPulse::echo("frame notice"));
    let now = echo.pulse.as_ref().unwrap().started + Duration::from_millis(300);
    echo.mtime_notice = Some(crate::tui::PositionNotice {
        label: "mtime".into(),
        since: now,
        fade: crate::tui::NoticeFade::Mtime,
    });
    let mut frame = Canvas::new(100, 3);
    let rect = canvas::Rect {
        x: 0,
        y: 2,
        width: 100,
        height: 1,
    };
    let mut sources = ordinary_echo_sources();
    sources.overlay = OverlayEcho::Exclusive(Some("frame notice"));
    echo.paint(&mut frame, rect, now, sources, empty_prompt());
    assert!(frame.row(2)[0].bg != canvas::DEFAULT_COLOR);
    assert_eq!(frame.row(2)[99].bg, canvas::DEFAULT_COLOR);
    let mut prompt = empty_prompt();
    prompt.prefix_footer = Some("C-x (1 of 2) [C-h help]");
    echo.paint(&mut frame, rect, now, sources, prompt);
    assert!(frame.row_text(2).contains("C-x (1 of 2)"));
    assert!(
        frame
            .row(2)
            .iter()
            .all(|cell| cell.bg == canvas::DEFAULT_COLOR)
    );
    assert!(echo.pulse.is_some() && echo.mtime_notice.is_some());
    prompt.prompt = Some(crate::tui::window::MinibufferPrompt {
        label: "Find: ",
        query: "café",
        cursor_byte: "café".len(),
        label_face: faces::DIRECTORY_SEARCH_PROMPT,
        suppressed_attrs: 0,
    });
    echo.paint(&mut frame, rect, now, sources, prompt);
    assert!(frame.row_text(2).starts_with("Find: café"));
    assert!(frame.row_text(2).contains("C-x (1 of 2)"));
    assert!(echo.pulse.is_some());
    assert!(echo.expire_pulse(now + Duration::from_millis(500)));
    assert!(echo.pulse.is_none() && echo.notice.is_some());
}

#[test]
fn warm_frame_echo_composition_and_prompt_paint_allocate_nothing() {
    use crate::faces;
    let now = Instant::now();
    for width in [100, 54] {
        let mut echo = composed_echo(now);
        echo.pulse = Some(crate::tui::LinkPulse::echo("frame notice"));
        let time = echo.pulse.as_ref().unwrap().started + Duration::from_millis(300);
        echo.mtime_notice = Some(crate::tui::PositionNotice {
            label: "mtime".into(),
            since: time,
            fade: crate::tui::NoticeFade::Mtime,
        });
        let mut frame = Canvas::new(width, 3);
        let rect = canvas::Rect {
            x: 0,
            y: 2,
            width,
            height: 1,
        };
        let mut query = empty_prompt();
        query.prompt = Some(crate::tui::window::MinibufferPrompt {
            label: "Find: ",
            query: "café long query",
            cursor_byte: 5,
            label_face: faces::DIRECTORY_SEARCH_PROMPT,
            suppressed_attrs: 0,
        });
        let mut prefix = empty_prompt();
        prefix.prefix_footer = Some("C-x (1 of 2) [C-h help]");
        for prompt in [empty_prompt(), query, prefix] {
            echo.paint(&mut frame, rect, time, ordinary_echo_sources(), prompt);
        }
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..20 {
                for prompt in [empty_prompt(), query, prefix] {
                    echo.paint(&mut frame, rect, time, ordinary_echo_sources(), prompt);
                }
            }
        });
        assert_eq!(allocations, 0, "width {width}");
    }
}

#[test]
fn styled_point_information_preserves_colors_and_fits_without_allocations() {
    use crate::tui::frame_echo::{EchoSources, OverlayEcho, Text};
    let plain = "let café: Result<λ, Error> = compute_value(); with additional details";
    let styled = "\x1b[38;2;255;0;0mlet\x1b[0m café: \x1b[38;2;0;255;0mResult<λ, Error>\x1b[0m = compute_value(); with additional details";
    let now = Instant::now();
    for width in [100, 54, 1] {
        let mut echo = composed_echo(now);
        echo.notice = None;
        echo.position_notice = None;
        let sources = EchoSources {
            overlay: OverlayEcho::Ordinary,
            other_hover: None,
            buffer_echo: None,
            point_information: Some(Text {
                plain,
                styled: Some(styled),
            }),
            overlay_menu_active: false,
        };
        let mut frame = Canvas::new(width, 3);
        let rect = canvas::Rect {
            x: 0,
            y: 2,
            width,
            height: 1,
        };
        echo.paint(&mut frame, rect, now, sources, empty_prompt());
        let red = frame.palette_rgb([255, 0, 0]);
        let green = frame.palette_rgb([0, 255, 0]);
        if width > 1 {
            assert_eq!(frame.row(2)[0].fg, red);
            assert_eq!(frame.row(2)[10].fg, green);
        }
        let row = frame.row_text(2);
        let visible = row.trim_end();
        if width == 100 {
            assert_eq!(visible, plain);
        } else {
            assert!(visible.ends_with('…'), "{visible:?}");
        }
        assert!(
            frame
                .row(2)
                .iter()
                .all(|cell| cell.bg == canvas::DEFAULT_COLOR)
        );
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..20 {
                echo.paint(&mut frame, rect, now, sources, empty_prompt());
            }
        });
        assert_eq!(allocations, 0, "width {width}");
        if width == 100 {
            echo.mtime_notice = Some(crate::tui::PositionNotice {
                label: "mtime".into(),
                since: now,
                fade: crate::tui::NoticeFade::Mtime,
            });
            echo.paint(&mut frame, rect, now, sources, empty_prompt());
            assert!(frame.row_text(2).trim_end().ends_with("mtime"));
            assert_eq!(frame.row(2)[0].fg, red);
        }
        echo.notice = Some(("higher priority".into(), None));
        echo.paint(&mut frame, rect, now, sources, empty_prompt());
        assert!(!frame.row_text(2).contains("Result"));
    }
}
