use super::*;
use crate::tui::{App, motion::CursorWindow};
use std::path::Path;
use unicode_width::UnicodeWidthStr;

fn text() -> String {
    format!("* Head\n{}\n", "alpha ".repeat(60))
}
fn navigation(name: &str, source: &str, width: usize) -> Navigation {
    let path = Path::new(name);
    Navigation::new(
        App::new(source, path, width, 30),
        None,
        false,
        path.to_owned(),
    )
}
/// The widest row of the buffer's text, in terminal columns.
fn widest(nav: &Navigation) -> usize {
    nav.app
        .rows()
        .iter()
        .map(|row| pere_text::strip_ansi(row).trim_end().width())
        .max()
        .unwrap()
}

/// Runs `core/set-fill-column` as the event loop does: the minibuffer
/// opens prefilled with the column, `typed` replaces it, and `RET`
/// (or `C-g` when `cancel`) ends it. Returns the prefilled text.
fn ask(nav: &mut Navigation, typed: &str, cancel: bool) -> String {
    use crate::tui::text_prompt::Action;
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
    let mut overlay = Overlay::default();
    dispatch(nav, &mut overlay, Command::SetFillColumn);
    let mut prompt = overlay.take_text_prompt().expect("the minibuffer opens");
    assert_eq!(prompt.purpose, Purpose::FillColumn);
    let key = |code, modifiers| Event::Key(KeyEvent::new(code, modifiers));
    let prefilled = prompt.text().to_owned();
    for _ in 0..prefilled.len() {
        prompt.handle(&key(KeyCode::Backspace, KeyModifiers::NONE));
    }
    for ch in typed.chars() {
        prompt.handle(&key(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    if cancel {
        let ended = prompt.handle(&key(KeyCode::Char('g'), KeyModifiers::CONTROL));
        assert_eq!(ended, Action::Cancel);
        TextPrompt::close(&mut nav.app, &mut nav.source_view);
    } else if let Action::Accept(text) = prompt.handle(&key(KeyCode::Enter, KeyModifiers::NONE)) {
        TextPrompt::close(&mut nav.app, &mut nav.source_view);
        prompt_accepted(nav, &text);
    } else {
        panic!("RET accepts");
    }
    prefilled
}

#[test]
fn setting_one_buffer_reflows_it_and_leaves_the_others_alone() {
    let mut org = navigation("one.org", &text(), 100);
    let other = navigation("two.org", &text(), 100);
    let markdown = navigation("three.md", &text(), 100);
    let before = (widest(&org), widest(&other), widest(&markdown));
    assert!(before.0 <= 80 && before.0 > 70, "{before:?}");
    assert_eq!(
        ask(&mut org, "60", false),
        "80",
        "prefilled with the column"
    );
    assert_eq!(org.app.echo_message.as_deref(), Some("Fill column 60"));
    assert!(widest(&org) <= 60 && widest(&org) > 50);
    assert_eq!((widest(&other), widest(&markdown)), (before.1, before.2));
    assert_eq!(
        ask(&mut org, "70", false),
        "60",
        "prefilled with the override"
    );
    assert!(widest(&org) <= 70 && widest(&org) > 60);
}

#[test]
fn numbers_outside_the_range_are_clamped_and_say_so() {
    let mut nav = navigation("clamp.org", &text(), 100);
    ask(&mut nav, "5", false);
    assert_eq!(nav.app.paragraph_layout.fill_column(), 20);
    assert_eq!(
        nav.app.echo_message.as_deref(),
        Some("Fill column 20 (kept within 20..500)")
    );
    assert!(widest(&nav) <= 20);
    ask(&mut nav, "9999", false);
    assert_eq!(nav.app.paragraph_layout.fill_column(), 500);
    assert_eq!(
        nav.app.echo_message.as_deref(),
        Some("Fill column 500 (kept within 20..500), rows wrap at 99")
    );
    assert!(widest(&nav) <= 99);
}

#[test]
fn a_non_number_or_a_cancel_changes_nothing() {
    let mut nav = navigation("same.org", &text(), 100);
    ask(&mut nav, "60", false);
    let rows = nav.app.rows();
    for typed in ["wide", "", "-3", "6 0"] {
        ask(&mut nav, typed, false);
        assert_eq!(nav.app.rows(), rows, "{typed:?}");
        assert_eq!(nav.app.buffer.shared_state().fill_column(), Some(60));
        assert!(
            nav.app
                .echo_message
                .as_deref()
                .is_some_and(|echo| echo.starts_with("Not a column number"))
        );
    }
    ask(&mut nav, "40", true);
    assert_eq!(nav.app.rows(), rows);
    assert_eq!(nav.app.buffer.shared_state().fill_column(), Some(60));
}

#[test]
fn reset_returns_to_the_default() {
    let mut nav = navigation("one.org", &text(), 100);
    let default = widest(&nav);
    ask(&mut nav, "40", false);
    assert!(widest(&nav) < default);
    dispatch(&mut nav, &mut Overlay::default(), Command::FillColumnReset);
    assert_eq!(widest(&nav), default);
    assert_eq!(nav.app.buffer.shared_state().fill_column(), None);
    assert_eq!(
        nav.app.echo_message.as_deref(),
        Some("Fill column 80 (the default)")
    );
}

#[test]
fn point_stays_on_its_source_byte_across_the_reflow() {
    let source = text();
    let byte = source.find("alpha alpha alpha").unwrap() + 24;
    let mut nav = navigation("point.org", &source, 100);
    nav.app.put_character_point(byte);
    assert_eq!(nav.app.character_hit().unwrap().byte, byte);
    ask(&mut nav, "50", false);
    assert_eq!(nav.app.character_hit().unwrap().byte, byte);
}

#[test]
fn another_window_of_the_buffer_follows_the_override() {
    let mut nav = navigation("shared.org", &text(), 100);
    let mut peer = nav.app.attached_view(100, 30, None);
    ask(&mut nav, "70", false);
    peer.refresh_buffer_state();
    assert_eq!(peer.paragraph_layout.fill_column(), 70);
    let late = nav.app.attached_view(100, 30, None);
    assert_eq!(late.paragraph_layout.fill_column(), 70);
}

#[test]
fn both_commands_are_in_m_x_and_have_no_key() {
    use crate::command_name::NameDisplay;
    use crate::mode::{MARKDOWN_MODE, ORG_MODE};
    use crate::tui::{help::keys_of, keymap::Keymap};
    let map = Keymap::document_defaults(crate::test_fixtures::catalog());
    for (command, name) in [
        (Command::SetFillColumn, "core/set-fill-column"),
        (Command::FillColumnReset, "core/fill-column-reset"),
    ] {
        assert_eq!(command.identity().render(NameDisplay::Qualified), name);
        for mode in [&ORG_MODE, &MARKDOWN_MODE] {
            assert_eq!(keys_of(&map, mode, command), "", "{name}");
        }
    }
}

#[test]
fn buffers_without_filled_text_say_so() {
    let mut nav = navigation("log.rs", "fn main() {}\n", 100);
    let mut overlay = Overlay::default();
    dispatch(&mut nav, &mut overlay, Command::SetFillColumn);
    assert!(overlay.is_none(), "no minibuffer opens");
    assert_eq!(
        nav.app.echo_message.as_deref(),
        Some("This buffer is not filled")
    );
}

/// A buffer whose text starts with `local`.
fn file_local(local: &str) -> Navigation {
    navigation("local.org", &format!("{local}{}", text()), 100)
}

#[test]
fn the_file_sets_its_own_fill_column() {
    let cookie = file_local("# -*- fill-column: 50 -*-\n");
    assert!((40..=50).contains(&widest(&cookie)), "{}", widest(&cookie));
    let block = navigation(
        "local.org",
        &format!(
            "{}\n# Local Variables:\n# fill-column: 50\n# End:\n",
            text()
        ),
        100,
    );
    assert_eq!(widest(&block), widest(&cookie));
    assert!(widest(&navigation("plain.org", &text(), 100)) > 70);
}

#[test]
fn the_override_beats_the_file_and_reset_returns_to_it() {
    let mut nav = file_local("# -*- fill-column: 50 -*-\n");
    let file = widest(&nav);
    assert_eq!(ask(&mut nav, "70", false), "50");
    assert!(widest(&nav) > file);
    dispatch(&mut nav, &mut Overlay::default(), Command::FillColumnReset);
    assert_eq!(widest(&nav), file);
    assert_eq!(
        nav.app.echo_message.as_deref(),
        Some("Fill column 50 (the file's)")
    );
}

#[test]
fn a_bad_file_value_is_a_diagnostic_and_keeps_the_default() {
    let nav = file_local("# -*- fill-column: wide -*-\n");
    assert!(widest(&nav) > 70);
    let document = nav.app.buffer.prepared_document();
    assert_eq!(document.file_fill_column(), None);
    assert!(
        document
            .diagnostics()
            .iter()
            .any(|message| message.contains("fill-column: wide ignored"))
    );
}
