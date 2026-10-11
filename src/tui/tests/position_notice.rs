//! Position notice fade and pending-open input.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};
use std::{
    collections::HashSet,
    time::{Duration, Instant},
};

#[test]
fn position_notice_lingers_for_one_second_then_fades_over_480_ms() {
    let since = Instant::now();
    let notice = crate::tui::PositionNotice {
        label: "12/40".to_owned(),
        since,
        fade: crate::tui::NoticeFade::Position,
    };
    let mut output = String::new();
    let mut shades = HashSet::new();
    for elapsed in [0, 500, 999] {
        let now = since + Duration::from_millis(elapsed);
        assert_eq!(notice.phase(now), 0);
        assert!(notice.render_into(now, &mut output));
        assert!(output.contains("38;2;128;128;128m"));
    }
    assert_eq!(notice.until_next_phase(since), Duration::from_secs(1));
    for phase in 0..12 {
        let now = since + Duration::from_millis(1000 + phase * 40);
        assert_eq!(notice.phase(now), phase as usize + 1);
        assert!(notice.render_into(now, &mut output));
        shades.insert(output.clone());
    }
    assert_eq!(shades.len(), 12);
    assert!(!notice.render_into(since + Duration::from_millis(1480), &mut output));
}

#[test]
fn pending_source_open_ignores_incidental_input() {
    assert!(!crate::tui::cancels_pending_open(
        &crossterm::event::Event::Key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE),)
    ));
    assert!(!crate::tui::cancels_pending_open(
        &crossterm::event::Event::Mouse(MouseEvent {
            kind: MouseEventKind::Moved,
            column: 3,
            row: 4,
            modifiers: KeyModifiers::NONE,
        },)
    ));
    assert!(crate::tui::cancels_pending_open(
        &crossterm::event::Event::Key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL),)
    ));
}
