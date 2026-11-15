use super::*;
use crate::tui::keymap::{Keymap, Mode, Resolution};
use crossterm::event::{KeyCode, KeyEventKind, KeyModifiers, MouseEvent};

const URL: &str =
    "https://example.com/a/very/long/path/that/goes/on/and/on/for/a/while?query=1&other=two";

fn open(now: Instant) -> Confirmation {
    Confirmation::new(ConfirmAction::OpenUrl(URL.to_owned()), now)
}

/// The keymap with `core/confirm-mode` active, as the event loop sets it.
fn resolve(key: KeyEvent) -> Option<Command> {
    let mut keymap = Keymap::document_defaults(crate::test_fixtures::catalog());
    keymap.set_modes(&crate::mode::ORG_MODE, &[Mode::Confirm], &[]);
    match keymap.feed(key) {
        Resolution::Command(command) => Some(command),
        _ => None,
    }
}

fn key(code: KeyCode, modifiers: KeyModifiers) -> Event {
    Event::Key(KeyEvent::new(code, modifiers))
}

fn mouse(kind: MouseEventKind, column: u16, row: u16) -> Event {
    Event::Mouse(MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    })
}

fn drawn(confirmation: &mut Confirmation, width: usize, height: usize) -> Vec<String> {
    let mut canvas = Canvas::new(width, height);
    confirmation.draw(&mut canvas, ScreenSize { width, height });
    canvas.text_rows()
}

#[test]
fn infeasible_box_keeps_wrap_cache_and_feasible_box_uses_full_frame() {
    let mut confirmation = open(Instant::now());
    let normal = confirmation
        .layout(ScreenSize {
            width: 80,
            height: 30,
        })
        .unwrap();
    assert_eq!(normal.outer, 76);
    let old_width = confirmation.wrapped_width;
    let old_rows = confirmation.wrapped.clone();
    assert!(
        confirmation
            .layout(ScreenSize {
                width: 5,
                height: 4
            })
            .is_none()
    );
    assert_eq!(
        (confirmation.wrapped_width, &confirmation.wrapped),
        (old_width, &old_rows)
    );
    let narrow = confirmation
        .layout(ScreenSize {
            width: 24,
            height: 8,
        })
        .unwrap();
    assert_eq!((narrow.outer, narrow.inner), (24, 20));
    let capped = confirmation
        .layout(ScreenSize {
            width: 81,
            height: 30,
        })
        .unwrap();
    assert_eq!(capped.outer, 76);
    let rows = drawn(&mut confirmation, 24, 8);
    assert!(rows.iter().take(7).any(|row| row.contains("[n] Cancel")));
    assert!(rows[7].trim().is_empty(), "echo remains outside modal");
}

#[test]
fn y_answers_yes_and_n_q_esc_and_c_g_answer_no() {
    let confirmation = open(Instant::now());
    let answer = |event: Event| confirmation.respond(&event, resolve);
    assert_eq!(
        answer(key(KeyCode::Char('y'), KeyModifiers::NONE)),
        Response::Answer(Answer::Yes)
    );
    for event in [
        key(KeyCode::Char('n'), KeyModifiers::NONE),
        key(KeyCode::Char('q'), KeyModifiers::NONE),
        key(KeyCode::Esc, KeyModifiers::NONE),
        key(KeyCode::Char('g'), KeyModifiers::CONTROL),
    ] {
        assert_eq!(answer(event), Response::Answer(Answer::No));
    }
}

#[test]
fn other_keys_and_the_view_bindings_do_nothing_while_open() {
    let confirmation = open(Instant::now());
    // `j` moves and `x` starts a prefix in the Org map below; `C-y` is
    // not `y`.
    for event in [
        key(KeyCode::Char('j'), KeyModifiers::NONE),
        key(KeyCode::Char('x'), KeyModifiers::NONE),
        key(KeyCode::Char('y'), KeyModifiers::CONTROL),
        key(KeyCode::Enter, KeyModifiers::NONE),
    ] {
        assert_eq!(confirmation.respond(&event, resolve), Response::Keep);
    }
}

#[test]
fn pointer_motion_releases_the_wheel_and_stray_clicks_keep_it_open() {
    let mut confirmation = open(Instant::now());
    drawn(&mut confirmation, 100, 30);
    for event in [
        mouse(MouseEventKind::Moved, 50, 14),
        mouse(MouseEventKind::Up(MouseButton::Left), 50, 14),
        mouse(MouseEventKind::Drag(MouseButton::Left), 50, 14),
        mouse(MouseEventKind::ScrollDown, 50, 14),
        mouse(MouseEventKind::Down(MouseButton::Left), 0, 0),
        mouse(MouseEventKind::Down(MouseButton::Right), 50, 14),
    ] {
        assert_eq!(confirmation.respond(&event, resolve), Response::Keep);
    }
    assert_eq!(
        confirmation.respond(&Event::Resize(80, 24), resolve),
        Response::PassThrough
    );
    assert_eq!(
        confirmation.respond(&Event::FocusGained, resolve),
        Response::PassThrough
    );
}

#[test]
fn a_click_on_a_button_answers_with_its_command() {
    let mut confirmation = open(Instant::now());
    for (width, height) in [(100, 30), (54, 30), (30, 30), (30, 10), (20, 12), (40, 3)] {
        let rows = drawn(&mut confirmation, width, height);
        for (label, answer) in [("[y] Open", Answer::Yes), ("[n] Cancel", Answer::No)] {
            let (row, column) = rows
                .iter()
                .enumerate()
                .find_map(|(row, text)| {
                    text.find(label)
                        .map(|byte| (row, text[..byte].chars().count()))
                })
                .unwrap_or_else(|| panic!("{label} not drawn at {width}x{height}: {rows:#?}"));
            let click = mouse(
                MouseEventKind::Down(MouseButton::Left),
                column as u16 + 1,
                row as u16,
            );
            assert_eq!(
                confirmation.respond(&click, resolve),
                Response::Answer(answer),
                "{label} at {width}x{height}"
            );
        }
    }
}

#[test]
fn the_whole_target_is_shown_wrapped_and_sanitized() {
    let mut confirmation = Confirmation::new(
        ConfirmAction::OpenUrl(format!("{URL}\u{1b}[31m\u{202e}")),
        Instant::now(),
    );
    for (width, height) in [(100, 30), (54, 30), (30, 30)] {
        let rows = drawn(&mut confirmation, width, height);
        let text: String = rows
            .iter()
            .filter_map(|row| {
                let inside = row.split('│').nth(1)?;
                Some(inside.trim().to_owned())
            })
            .collect();
        assert!(
            text.contains(&format!("{URL}?[31m?")),
            "{width}x{height}: {rows:#?}"
        );
        assert!(rows.iter().any(|row| row.contains("Open link in browser?")));
        assert!(rows.iter().any(|row| row.contains("Cancels in 5 s")));
        assert!(rows.iter().all(|row| !row.contains('\u{1b}')));
    }
}

#[test]
fn a_frame_too_short_for_the_target_ends_it_with_an_ellipsis() {
    let mut confirmation = open(Instant::now());
    let rows = drawn(&mut confirmation, 30, 6);
    assert!(rows[2].contains('…'), "{rows:#?}");
    assert!(rows[3].contains("[n] Cancel"), "{rows:#?}");
    // The echo area row stays free.
    assert_eq!(rows[5].trim(), "");
}

#[test]
fn the_countdown_steps_each_second_and_answers_no_at_the_deadline() {
    let start = Instant::now();
    let mut confirmation = open(start);
    let second = Duration::from_secs(1);
    assert_eq!(confirmation.due(), start + second);
    assert_eq!(confirmation.tick(start + second / 2), Tick::Unchanged);
    assert_eq!(confirmation.tick(start + second), Tick::Changed);
    assert!(
        drawn(&mut confirmation, 100, 30)
            .iter()
            .any(|row| row.contains("Cancels in 4 s"))
    );
    assert_eq!(confirmation.due(), start + 2 * second);
    assert_eq!(confirmation.tick(start + 4 * second), Tick::Changed);
    assert!(
        drawn(&mut confirmation, 100, 30)
            .iter()
            .any(|row| row.contains("Cancels in 1 s"))
    );
    assert_eq!(confirmation.due(), start + TIMEOUT);
    assert_eq!(
        confirmation.tick(start + TIMEOUT - Duration::from_millis(1)),
        Tick::Unchanged
    );
    assert_eq!(confirmation.tick(start + TIMEOUT), Tick::Expired);
    assert_eq!(
        confirmation.action(),
        &ConfirmAction::OpenUrl(URL.to_owned())
    );
}

#[test]
fn a_warm_redraw_allocates_nothing() {
    let mut confirmation = open(Instant::now());
    let screen = ScreenSize {
        width: 54,
        height: 30,
    };
    let mut canvas = Canvas::new(screen.width, screen.height);
    confirmation.draw(&mut canvas, screen);
    let ((), count) = crate::alloc_count::count_allocations(|| {
        canvas.begin_frame(screen.width, screen.height);
        confirmation.draw(&mut canvas, screen);
    });
    assert_eq!(count, 0);
}

#[test]
fn key_releases_never_reach_it() {
    // The loop drops releases before any handler (`ignored_input`);
    // a release that got here would still not answer.
    let confirmation = open(Instant::now());
    let mut release = KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE);
    release.kind = KeyEventKind::Release;
    assert_eq!(
        confirmation.respond(&Event::Key(release), resolve),
        Response::Keep
    );
}
