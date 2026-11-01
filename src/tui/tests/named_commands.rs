use super::support::app;
use crate::tui::keymap::Command;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

#[test]
fn named_document_navigation_and_fold_match_the_key_adapters() {
    let mut named = app();
    let mut keyed = app();
    assert!(named.named_input_command(Command::NextSibling));
    keyed.key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE));
    assert_eq!(
        named
            .heading_at_cursor()
            .map(|heading| heading.title.as_str()),
        keyed
            .heading_at_cursor()
            .map(|heading| heading.title.as_str())
    );

    let mut named = app();
    let mut keyed = app();
    assert!(named.named_input_command(Command::FoldChildren));
    keyed.key(KeyEvent::new(KeyCode::Right, KeyModifiers::ALT));
    assert_eq!(named.folded, keyed.folded);
    assert_eq!(named.cursor, keyed.cursor);
}

#[test]
fn named_tree_motion_uses_the_companion_cursor() {
    let mut named = app();
    let mut keyed = app();
    named.enter_tree();
    keyed.enter_tree();

    assert!(named.named_input_command(Command::NextSibling));
    keyed.tree_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE));
    let tree_cursor = |app: &crate::tui::App| app.tree_cache.as_ref().unwrap().cursor;
    assert_eq!(tree_cursor(&named), tree_cursor(&keyed));

    assert!(named.named_input_command(Command::End));
    keyed.tree_key(KeyEvent::new(KeyCode::Char('G'), KeyModifiers::SHIFT));
    assert_eq!(tree_cursor(&named), tree_cursor(&keyed));
}

#[test]
fn named_motion_restarts_the_document_and_tree_recenter_cycles() {
    let control_l = KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL);
    let down = KeyEvent::new(KeyCode::Down, KeyModifiers::NONE);
    let mut named = app();
    let mut keyed = app();
    named.named_input_command(Command::Recenter);
    keyed.key(control_l);
    named.named_input_command(Command::LineDown);
    keyed.key(down);
    assert_eq!(named.recenter, keyed.recenter);
    named.named_input_command(Command::Recenter);
    keyed.key(control_l);
    assert_eq!((named.cursor, named.top), (keyed.cursor, keyed.top));

    named.enter_tree();
    keyed.enter_tree();
    named.named_input_command(Command::Recenter);
    keyed.tree_key(control_l);
    named.named_input_command(Command::NextSibling);
    keyed.tree_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE));
    assert_eq!(
        named.tree_cache.as_ref().unwrap().recenter,
        keyed.tree_cache.as_ref().unwrap().recenter
    );
    named.named_input_command(Command::Recenter);
    keyed.tree_key(control_l);
    assert_eq!(
        named.tree_cache.as_ref().unwrap().top,
        keyed.tree_cache.as_ref().unwrap().top
    );
}

#[test]
fn selected_document_capabilities_follow_prompt_and_commands() {
    use crate::tui::buffer::SelectedView;
    let mut view = app();
    assert!(view.scroll_body_enabled());
    assert_eq!(view.selected_input_mode(), None);
    assert!(!view.selected_search_command(None, None, None));
    assert!(view.selected_named_command(Command::IsearchForward));
    assert!(view.selected_input_mode().is_some());
    assert!(!view.scroll_body_enabled());
    assert!(view.selected_search_command(Some(Command::InputSelfInsert), None, Some("banana")));
    assert!(view.link_flash_deadline().is_none());
    assert!(!view.expire_link_flash(std::time::Instant::now()));
}

#[test]
fn selected_embedded_work_retains_stage_and_geometry_facts() {
    use crate::tui::buffer::SelectedView;
    let mut view = app();
    let work = view.embedded_code_work().unwrap();
    assert!(!work.stage_requested(false));
    assert!(!work.stage_requested(true));
    assert!(!work.geometry_hold());
    assert!(!work.code_or_search_pending());
    view.stage_drop = true;
    let work = view.embedded_code_work().unwrap();
    assert!(!work.stage_requested(false));
    assert!(work.stage_requested(true));
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..32 {
            assert!(view.embedded_code_work().unwrap().stage_requested(true));
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn selected_document_outline_notice_respects_active_input() {
    use crate::tui::{buffer::SelectedView, App};
    let mut view = App::new("plain text\n", std::path::Path::new("plain.org"), 80, 24);
    assert_eq!(view.outline_unavailable(), Some("No outline for this file"));
    assert_eq!(
        view.outline_frame_notice(),
        Some("No outline for this file")
    );
    view.start_search(1);
    assert_eq!(view.outline_frame_notice(), None);
}
