use super::*;
use crate::event_trace::{Context, EventId, Record};
use crate::tui::interaction_input::{InputEvent, Stamp};
use crate::tui::interaction_statistics::Kind;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};

#[test]
fn executed_cursor_follower_keeps_its_resolved_name_and_original_observation() {
    let mut keymap =
        super::super::keymap::Keymap::document_defaults(crate::test_fixtures::catalog());
    keymap.set_modes(&crate::document::mode::ORG_MODE, &[]);
    let key = KeyEvent::new(KeyCode::Down, KeyModifiers::NONE);
    let follower = InputEvent::with_stamp(
        Event::Key(key),
        Some(Stamp {
            id: 42,
            kind: Kind::Key,
            started: std::time::Instant::now(),
        }),
    );
    let outer = Context::root(EventId(41));
    let _scope = crate::event_trace::context_guard(outer);
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..100 {
            assert!(follows(
                &keymap,
                &follower.event,
                KeyChord::from(key),
                ViewCommand::LineDown
            ));
            std::assert_matches!(
                super::super::interaction_context::input_command_record(&follower, ViewCommand::LineDown),
                Some(Record::Command { context, name: "next-line", .. })
                    if context.event_id == EventId(42)
            );
        }
    });
    assert_eq!(allocations, 0);
    assert_eq!(crate::event_trace::current(), Some(outer));
    assert_eq!(follower.stamp.as_ref().unwrap().id, 42);
    keymap
        .bind_kbd_in(
            super::super::keymap::Scope::Override,
            "<down>",
            ViewCommand::BackwardChar,
        )
        .unwrap();
    assert!(!follows(
        &keymap,
        &follower.event,
        KeyChord::from(key),
        ViewCommand::LineDown
    ));
}
