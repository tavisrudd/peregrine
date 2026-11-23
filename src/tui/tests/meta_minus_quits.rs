//! `M--` quits from every view state, through the keymap modes `run_core`
//! sets for it, and during startup typeahead.

use super::super::{
    FileInfoAction, KeyMode, Keymap, TypeaheadInput,
    file_info::FileInfo,
    input_orchestration::{override_exit, override_quits},
    typeahead_input,
};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use pere_core::mode::MajorMode;

fn meta_minus(modifiers: KeyModifiers, kind: KeyEventKind) -> Event {
    Event::Key(KeyEvent::new_with_kind(KeyCode::Char('-'), modifiers, kind))
}

/// `M--` quits with the keymap in the modes `run_core` sets for a
/// state: legacy `ESC -` and kitty CSI-u presses and repeats, with
/// Alt or Meta, also after a pending prefix; a release never quits.
fn assert_quits(major: &'static MajorMode, minors: &[KeyMode]) {
    for modifiers in [KeyModifiers::ALT, KeyModifiers::META] {
        for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
            let mut keymap = Keymap::document_defaults(crate::test_fixtures::catalog());
            keymap.set_modes(major, minors);
            assert!(override_quits(&mut keymap, &meta_minus(modifiers, kind)));
            // After a pending `x` prefix, too.
            let mut keymap = Keymap::document_defaults(crate::test_fixtures::catalog());
            keymap.set_modes(major, minors);
            keymap.feed(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
            assert!(override_quits(&mut keymap, &meta_minus(modifiers, kind)));
            assert!(
                keymap.which_key_choices().is_none(),
                "the prefix is dropped"
            );
        }
    }
    let mut keymap = Keymap::document_defaults(crate::test_fixtures::catalog());
    keymap.set_modes(major, minors);
    assert!(!override_quits(
        &mut keymap,
        &meta_minus(KeyModifiers::ALT, KeyEventKind::Release)
    ));
    assert!(!override_quits(
        &mut keymap,
        &Event::Key(KeyEvent::new(KeyCode::Char('-'), KeyModifiers::NONE))
    ));
    // `C-M-g` exits quietly from the same states.
    let control_meta_g = Event::Key(KeyEvent::new(
        KeyCode::Char('g'),
        KeyModifiers::CONTROL | KeyModifiers::ALT,
    ));
    assert_eq!(
        override_exit(&mut keymap, &control_meta_g),
        Some((
            super::super::ViewCommand::QuitQuietly,
            super::super::quit_wait::ExitIntent::Cancel
        ))
    );
}

/// A view state: the major modes and the minor modes `run_core` sets for it.
type State = (&'static MajorMode, &'static [KeyMode]);

/// Checks before a case's states that are not a keymap state.
type Extra = fn();

fn nothing() {}

fn file_info_panel_keeps_keys() {
    // The panel keeps every key it gets, so the override must run first.
    let mut info = FileInfo::open(
        std::env::temp_dir(),
        None,
        crate::test_fixtures::CATALOG.fallback(),
    );
    let key = meta_minus(KeyModifiers::ALT, KeyEventKind::Press);
    assert_eq!(info.handle(&key), FileInfoAction::Keep);
}

fn startup_queues_other_keys() {
    let key = meta_minus(KeyModifiers::ALT, KeyEventKind::Press);
    std::assert_matches!(typeahead_input(&key), TypeaheadInput::Queue);
}

#[test]
fn meta_minus_quits_from_every_view_state() {
    use KeyMode::*;
    let (org, markdown, rust, log) = (
        &crate::document::mode::ORG_MODE,
        &crate::document::mode::MARKDOWN_MODE,
        &pere_lang::modes::RUST_MODE,
        &crate::mode::LOG_MODE,
    );
    let cases: &[(&str, (Extra, &[State]))] = &[
        (
            "in the document view",
            (
                nothing,
                &[(org, &[]), (markdown, &[]), (rust, &[]), (log, &[])],
            ),
        ),
        (
            "in the command palette",
            (nothing, &[(org, &[Minibuffer, CommandPalette])]),
        ),
        (
            "in the file picker",
            (
                nothing,
                &[
                    (org, &[Minibuffer, FindFile]),
                    (rust, &[Minibuffer, BufferSearch]),
                ],
            ),
        ),
        (
            "in the mark pickers",
            (nothing, &[(org, &[Minibuffer, MarkSearch])]),
        ),
        (
            "in isearch",
            (
                nothing,
                &[
                    (org, &[Minibuffer, Isearch]),
                    (rust, &[Minibuffer, Isearch]),
                ],
            ),
        ),
        (
            "in heading and tree search",
            (
                nothing,
                &[
                    (org, &[Minibuffer, HeadingSearch]),
                    (rust, &[Minibuffer, HeadingSearch]),
                    (org, &[Minibuffer, TreeSearch]),
                    (org, &[Tree]),
                ],
            ),
        ),
        ("in xref", (nothing, &[(rust, &[Minibuffer, Xref])])),
        (
            "in the file info panel",
            (file_info_panel_keeps_keys, &[(org, &[])]),
        ),
        // The window keeps every key it does not bind, so the override
        // must run first.
        (
            "in the confirmation window",
            (nothing, &[(org, &[Confirm])]),
        ),
        (
            "while the first source view loads",
            (startup_queues_other_keys, &[(rust, &[])]),
        ),
    ];
    super::support::each_case(cases, |_, (extra, states)| {
        extra();
        for &(major, minors) in states {
            assert_quits(major, minors);
        }
    });
}
