//! `M--` quits from every view state, through the keymap modes `run_core`
//! sets for it, and during startup typeahead.

use super::super::{
    FileInfoAction, KeyMode, Keymap, TypeaheadInput, file_info::FileInfo,
    input_orchestration::override_quits, typeahead_input,
};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

fn meta_minus(modifiers: KeyModifiers, kind: KeyEventKind) -> Event {
    Event::Key(KeyEvent::new_with_kind(KeyCode::Char('-'), modifiers, kind))
}

/// `M--` quits with the keymap in the modes `run_core` sets for a
/// state: legacy `ESC -` and kitty CSI-u presses and repeats, with
/// Alt or Meta, also after a pending prefix; a release never quits.
fn assert_quits(major: &'static pere_core::mode::MajorMode, minors: &[KeyMode]) {
    for modifiers in [KeyModifiers::ALT, KeyModifiers::META] {
        for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
            let mut keymap = Keymap::document_defaults(crate::test_fixtures::catalog());
            keymap.set_modes(major, minors, &[]);
            assert!(override_quits(&mut keymap, &meta_minus(modifiers, kind)));
            // After a pending `x` prefix, too.
            let mut keymap = Keymap::document_defaults(crate::test_fixtures::catalog());
            keymap.set_modes(major, minors, &[]);
            keymap.feed(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
            assert!(override_quits(&mut keymap, &meta_minus(modifiers, kind)));
            assert!(
                keymap.which_key_choices().is_none(),
                "the prefix is dropped"
            );
        }
    }
    let mut keymap = Keymap::document_defaults(crate::test_fixtures::catalog());
    keymap.set_modes(major, minors, &[]);
    assert!(!override_quits(
        &mut keymap,
        &meta_minus(KeyModifiers::ALT, KeyEventKind::Release)
    ));
    assert!(!override_quits(
        &mut keymap,
        &Event::Key(KeyEvent::new(KeyCode::Char('-'), KeyModifiers::NONE))
    ));
}

#[test]
fn in_the_document_view() {
    assert_quits(&crate::mode::ORG_MODE, &[]);
    assert_quits(&crate::mode::MARKDOWN_MODE, &[]);
    assert_quits(&crate::mode::RUST_MODE, &[]);
    assert_quits(&crate::mode::LOG_MODE, &[]);
}

#[test]
fn in_the_command_palette() {
    assert_quits(
        &crate::mode::ORG_MODE,
        &[KeyMode::Minibuffer, KeyMode::CommandPalette],
    );
}

#[test]
fn in_the_file_picker() {
    assert_quits(
        &crate::mode::ORG_MODE,
        &[KeyMode::Minibuffer, KeyMode::FindFile],
    );
    assert_quits(
        &crate::mode::RUST_MODE,
        &[KeyMode::Minibuffer, KeyMode::BufferSearch],
    );
}

#[test]
fn in_the_mark_pickers() {
    assert_quits(
        &crate::mode::ORG_MODE,
        &[KeyMode::Minibuffer, KeyMode::MarkSearch],
    );
}

#[test]
fn in_isearch() {
    assert_quits(
        &crate::mode::ORG_MODE,
        &[KeyMode::Minibuffer, KeyMode::Isearch],
    );
    assert_quits(
        &crate::mode::RUST_MODE,
        &[KeyMode::Minibuffer, KeyMode::Isearch],
    );
}

#[test]
fn in_heading_and_tree_search() {
    assert_quits(
        &crate::mode::ORG_MODE,
        &[KeyMode::Minibuffer, KeyMode::HeadingSearch],
    );
    assert_quits(
        &crate::mode::RUST_MODE,
        &[KeyMode::Minibuffer, KeyMode::HeadingSearch],
    );
    assert_quits(
        &crate::mode::ORG_MODE,
        &[KeyMode::Minibuffer, KeyMode::TreeSearch],
    );
    assert_quits(&crate::mode::ORG_MODE, &[KeyMode::Tree]);
}

#[test]
fn in_xref() {
    assert_quits(
        &crate::mode::RUST_MODE,
        &[KeyMode::Minibuffer, KeyMode::Xref],
    );
}

#[test]
fn in_the_file_info_panel() {
    // The panel keeps every key it gets, so the override must run first.
    let mut info = FileInfo::open(
        std::env::temp_dir(),
        None,
        crate::test_fixtures::CATALOG.fallback(),
    );
    let key = meta_minus(KeyModifiers::ALT, KeyEventKind::Press);
    assert_eq!(info.handle(&key), FileInfoAction::Keep);
    assert_quits(&crate::mode::ORG_MODE, &[]);
}

#[test]
fn in_the_confirmation_window() {
    // The window keeps every key it does not bind, so the override
    // must run first.
    assert_quits(&crate::mode::ORG_MODE, &[KeyMode::Confirm]);
}

#[test]
fn while_the_first_source_view_loads() {
    // Startup queues every other key for later.
    let key = meta_minus(KeyModifiers::ALT, KeyEventKind::Press);
    std::assert_matches!(typeahead_input(&key), TypeaheadInput::Queue);
    assert_quits(&crate::mode::RUST_MODE, &[]);
}
