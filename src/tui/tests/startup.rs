//! Logging, held folds, typeahead and diagnostics.

use super::support::plain_rows;
use crate::tui::App;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use std::path::Path;

#[test]
fn every_confirmation_answer_has_its_log_event_and_echo() {
    use crate::tui::{confirmation_outcome, Answer, LinkEvent};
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
    // The heading is in the backward scan, but its folded body extends
    // past the bounded slice. The next visible heading is not known yet.
    app.set_point_row(row_of(&app, 100));
    app.top = app.cursor - 5;
    let (show_drawers, folded, anchor) = app
        .viewport_change(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE))
        .unwrap();
    assert!(app
        .prepare_viewport_preview(show_drawers, &folded, anchor)
        .is_none());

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
    let old = (app.cursor, app.top, app.source_point().cloned());
    app.retain_stage_landing(1);
    assert_eq!((app.cursor, app.top, app.source_point().cloned()), old);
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
    use crate::tui::{typeahead_input, TypeaheadInput};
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
fn pending_visit_and_typeahead_share_command_input_policy() {
    use crate::tui::input_orchestration::{cancels_pending_visit, typeahead_input, TypeaheadInput};
    use crossterm::event::{Event, KeyEventKind};
    for button in [MouseButton::Left, MouseButton::Middle, MouseButton::Right] {
        for (kind, cancels) in [
            (MouseEventKind::Down(button), true),
            (MouseEventKind::Up(button), false),
            (MouseEventKind::Drag(button), false),
        ] {
            let event = Event::Mouse(MouseEvent {
                kind,
                column: 4,
                row: 4,
                modifiers: KeyModifiers::NONE,
            });
            assert_eq!(cancels_pending_visit(&event), cancels);
            assert_eq!(
                typeahead_input(&event),
                if cancels {
                    TypeaheadInput::Queue
                } else {
                    TypeaheadInput::Ignore
                }
            );
        }
    }
    for kind in [
        MouseEventKind::ScrollUp,
        MouseEventKind::ScrollDown,
        MouseEventKind::ScrollLeft,
        MouseEventKind::ScrollRight,
    ] {
        let event = Event::Mouse(MouseEvent {
            kind,
            column: 4,
            row: 4,
            modifiers: KeyModifiers::NONE,
        });
        assert!(cancels_pending_visit(&event));
        assert_eq!(typeahead_input(&event), TypeaheadInput::Queue);
    }
    let release = Event::Key(KeyEvent::new_with_kind(
        KeyCode::Char('q'),
        KeyModifiers::NONE,
        KeyEventKind::Release,
    ));
    assert!(!cancels_pending_visit(&release));
    assert_eq!(typeahead_input(&release), TypeaheadInput::Ignore);
    let paste = Event::Paste("text".into());
    assert!(!cancels_pending_visit(&paste));
    assert_eq!(typeahead_input(&paste), TypeaheadInput::Queue);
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
    let mut nav = crate::tui::navigation::Navigation::new(app, None, false, path.to_owned());
    let mut messages = crate::tui::message_log::MessageLog::default();
    let duplicate = crate::paths::DuplicateId {
        summary: "Duplicate ID in 2 files; opened a.org".to_owned(),
        details: String::new(),
        id: "x".to_owned(),
        root: "/srv/notes".into(),
        chosen: path.to_owned(),
        others: vec!["/srv/notes/b.org".into()],
    };
    crate::tui::announce_duplicate_id(&mut nav, &mut messages, &duplicate);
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
        crate::tui::message_log::EchoKind::Logged,
    );
    assert_eq!(messages.entries().count(), 1);
}
