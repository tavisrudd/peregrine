//! Releases and modifiers, bindings, repaint, and search and narrowing input.

use super::support::plain_rows;
use crate::navigation_target::{InitialTarget, JumpTarget};
use crate::tui::App;
use crate::tui::keymap::Command as ViewCommand;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::path::Path;

#[test]
fn release_and_modifier_events_are_dropped_before_dispatch() {
    use crate::tui::{KeyEventKind, KeyResolution, Keymap, ignored_input};
    use crossterm::event::{Event, ModifierKeyCode};
    let press = |code, modifiers| Event::Key(KeyEvent::new(code, modifiers));
    let release = |code, modifiers| {
        Event::Key(KeyEvent::new_with_kind(
            code,
            modifiers,
            KeyEventKind::Release,
        ))
    };
    let ctrl = KeyModifiers::CONTROL;
    let bare_ctrl = KeyCode::Modifier(ModifierKeyCode::LeftControl);
    assert!(ignored_input(&release(
        KeyCode::Char('q'),
        KeyModifiers::NONE
    )));
    assert!(ignored_input(&press(bare_ctrl, ctrl)));
    assert!(!ignored_input(&press(
        KeyCode::Char('q'),
        KeyModifiers::NONE
    )));
    assert!(!ignored_input(&Event::Key(KeyEvent::new_with_kind(
        KeyCode::Down,
        KeyModifiers::NONE,
        KeyEventKind::Repeat,
    ))));

    // C-x, release everything, press Ctrl again, then C-f: the keymap sees
    // only the two chords and resolves the command.
    let mut keymap = Keymap::document_defaults(crate::test_fixtures::catalog());
    keymap.set_modes(&crate::document::mode::ORG_MODE, &[]);
    let mut last = None;
    for event in [
        press(bare_ctrl, ctrl),
        press(KeyCode::Char('x'), ctrl),
        release(KeyCode::Char('x'), ctrl),
        release(bare_ctrl, KeyModifiers::NONE),
        press(bare_ctrl, ctrl),
        press(KeyCode::Char('f'), ctrl),
        release(KeyCode::Char('f'), ctrl),
    ] {
        if ignored_input(&event) {
            continue;
        }
        let Event::Key(key) = event else {
            unreachable!()
        };
        last = Some(keymap.feed(key));
    }
    assert_eq!(
        last,
        Some(KeyResolution::Command(
            crate::tui::keymap::Command::SetMajorMode(&crate::mode::DIRECTORY_MODE)
        ))
    );
}

#[test]
fn document_keys_match_modifiers_exactly() {
    let source = "* One\n:PROPERTIES:\n:ID: one\n:END:\nBody\n** Two\nMore\n";
    let mut app = App::new(source, Path::new("keys.org"), 80, 24);
    let ctrl = |ch| KeyEvent::new(KeyCode::Char(ch), KeyModifiers::CONTROL);
    let alt = |ch| KeyEvent::new(KeyCode::Char(ch), KeyModifiers::ALT);
    assert!(!app.key(ctrl('q')));
    assert!(!app.key(alt('q')));
    assert!(!app.key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::SHIFT)));
    app.key(ctrl('d'));
    app.key(alt('d'));
    assert!(!app.show_drawers);
    app.key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE));
    assert!(app.show_drawers);

    let two = plain_rows(&app)
        .iter()
        .position(|row| row.contains("Two"))
        .unwrap();
    app.set_point_row(two);
    app.key(ctrl('u'));
    app.key(KeyEvent::new(KeyCode::Down, KeyModifiers::SHIFT));
    assert_eq!(app.cursor, two);
    app.key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::NONE));
    assert!(app.cursor < two);
    assert!(app.key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE)));
}

#[test]
fn control_l_repaints_only_outside_a_minibuffer() {
    let control_l =
        crossterm::event::Event::Key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL));
    assert!(crate::tui::input_orchestration::refreshes_screen(
        &control_l, false
    ));
    // In the file picker C-l is the parent directory.
    assert!(!crate::tui::input_orchestration::refreshes_screen(
        &control_l, true
    ));
    let plain_l =
        crossterm::event::Event::Key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE));
    assert!(!crate::tui::input_orchestration::refreshes_screen(
        &plain_l, false
    ));
}

#[test]
fn zoom_widening_keys_leave_an_open_search_alone() {
    use crate::tui::{navigation::Navigation, widen_partial_zoom_command, zoom_source_section};
    let path = Path::new("t.org");
    let raw = "* Top\ntop text\n** Sub A\nsub text\n* Other\nother text\n";
    let document =
        crate::document::OutlineDocument::from_source(&crate::document::mode::ORG_MODE, raw, path);
    let target = InitialTarget::Jump(JumpTarget::Heading("Sub A".to_owned()));
    let section = zoom_source_section(&document, &target).unwrap();
    let start =
        pere_text::checked_substr_range(&document, section, "section borrows from document").start;
    let mut app = App::from_document(
        &document.section(start..start + section.len()),
        path,
        80,
        24,
    );
    app.source_byte_base = start;
    let mut nav = Navigation::new(app, None, true, path.to_owned());
    let key = |ch| KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE);

    // `/t` searches the zoomed section; `t` is text, not the tree.
    nav.app.key(key('/'));
    assert!(
        !widen_partial_zoom_command(
            &mut nav,
            &document,
            Some(&target),
            ViewCommand::ToggleTree,
            80,
            24
        )
        .unwrap()
    );
    nav.app.key(key('t'));
    assert_eq!(nav.app.search().unwrap().query, "t");
    assert!(nav.partial_zoom);

    nav.app.cancel_search();
    assert!(
        widen_partial_zoom_command(
            &mut nav,
            &document,
            Some(&target),
            ViewCommand::ToggleTree,
            80,
            24
        )
        .unwrap()
    );
    assert!(!nav.partial_zoom);
    assert!(nav.app.tree_only());
    assert!(nav.app.tree_cache.as_ref().unwrap().state.shown);
    assert_eq!(nav.app.source.len(), raw.len());
}

/// A `--zoom` view counts as narrowed: the narrowing toggle and `w`
/// widen it to the whole document.
#[test]
fn narrowing_toggle_widens_a_zoom_section() {
    use crate::tui::{ScreenSize, navigation::Navigation, run_narrowing, zoom_source_section};
    let path = Path::new("t.org");
    let raw = "* Top\ntop text\n** Sub A\nsub text\n* Other\nother text\n";
    let document =
        crate::document::OutlineDocument::from_source(&crate::document::mode::ORG_MODE, raw, path);
    let target = InitialTarget::Jump(JumpTarget::Heading("Sub A".to_owned()));
    let screen = ScreenSize {
        width: 80,
        height: 24,
    };
    for command in [ViewCommand::NarrowToSubtreeToggle, ViewCommand::Widen] {
        let section = zoom_source_section(&document, &target).unwrap();
        let start =
            pere_text::checked_substr_range(&document, section, "section borrows from document")
                .start;
        let mut app = App::from_document(
            &document.section(start..start + section.len()),
            path,
            80,
            24,
        );
        app.source_byte_base = start;
        let mut nav = Navigation::new(app, None, true, path.to_owned());
        run_narrowing(&mut nav, &document, Some(&target), command, screen);
        assert!(!nav.partial_zoom, "{command:?}");
        assert_eq!(nav.app.source.len(), raw.len(), "{command:?}");
        assert_eq!(nav.app.narrowed_to, None, "{command:?}");
        assert!(nav.app.plain_rows().join("\n").contains("other text"));
    }
}
