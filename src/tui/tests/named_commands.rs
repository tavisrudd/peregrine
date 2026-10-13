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
