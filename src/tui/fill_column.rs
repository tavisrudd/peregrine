//! The buffer-local fill column commands.
use super::{keymap::Command, navigation::Navigation};

/// `core/fill-column-wider`, `core/fill-column-narrower` and
/// `core/fill-column-reset`: set the fill column of the buffer on screen,
/// which every window of it follows and no other buffer does, and say it.
/// The window reflows now; its point stays on its source position.
pub(super) fn run_command(nav: &mut Navigation, command: Command) {
    use crate::render::{FILL_COLUMN_RANGE, FILL_COLUMN_STEP};
    if nav.source_view.is_some() || nav.app.buffer.major_mode.document().is_none() {
        nav.echo("This buffer is not filled".to_owned());
        return;
    }
    let current = nav.app.paragraph_layout.fill_column();
    let next = match command {
        Command::FillColumnWider => Some(
            current
                .saturating_add(FILL_COLUMN_STEP)
                .min(*FILL_COLUMN_RANGE.end()),
        ),
        Command::FillColumnNarrower => Some(
            current
                .saturating_sub(FILL_COLUMN_STEP)
                .max(*FILL_COLUMN_RANGE.start()),
        ),
        Command::FillColumnReset => None,
        _ => return,
    };
    nav.app.buffer.shared.set_fill_column(next);
    nav.app.refresh_buffer_state();
    let column = nav.app.paragraph_layout.fill_column();
    let width = nav.app.rendered_width.saturating_sub(1).max(20);
    let mut message = format!("Fill column {column}");
    if next.is_none() {
        message.push_str(" (the mode's)");
    } else if column == current {
        message.push_str(" (the limit)");
    }
    if column > width {
        message.push_str(&format!(", rows wrap at {width}"));
    }
    nav.echo(message);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::{motion::CursorWindow, strip_ansi, App};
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
            .map(|row| strip_ansi(row).trim_end().width())
            .max()
            .unwrap()
    }

    #[test]
    fn overriding_one_buffer_reflows_it_and_leaves_the_others_alone() {
        let mut org = navigation("one.org", &text(), 100);
        let other = navigation("two.org", &text(), 100);
        let markdown = navigation("three.md", &text(), 100);
        let before = (widest(&org), widest(&other), widest(&markdown));
        assert!(before.0 <= 80 && before.0 > 70, "{before:?}");
        run_command(&mut org, Command::FillColumnNarrower);
        assert_eq!(org.app.echo_message.as_deref(), Some("Fill column 70"));
        assert!(widest(&org) <= 70 && widest(&org) > 60);
        assert_eq!((widest(&other), widest(&markdown)), (before.1, before.2));
        run_command(&mut org, Command::FillColumnNarrower);
        assert!(widest(&org) <= 60);
        run_command(&mut org, Command::FillColumnWider);
        run_command(&mut org, Command::FillColumnWider);
        assert_eq!(widest(&org), before.0);
        assert_eq!(org.app.paragraph_layout.fill_column(), 80);
    }

    #[test]
    fn reset_returns_to_the_mode_default() {
        let mut nav = navigation("one.org", &text(), 100);
        let default = widest(&nav);
        run_command(&mut nav, Command::FillColumnNarrower);
        run_command(&mut nav, Command::FillColumnNarrower);
        assert!(widest(&nav) < default);
        run_command(&mut nav, Command::FillColumnReset);
        assert_eq!(widest(&nav), default);
        assert_eq!(nav.app.buffer.shared.fill_column(), None);
        assert_eq!(
            nav.app.echo_message.as_deref(),
            Some("Fill column 80 (the mode's)")
        );
    }

    #[test]
    fn the_override_never_exceeds_the_window() {
        let mut nav = navigation("narrow.org", &text(), 54);
        for _ in 0..60 {
            run_command(&mut nav, Command::FillColumnWider);
        }
        assert_eq!(nav.app.paragraph_layout.fill_column(), 500);
        assert!(widest(&nav) <= 53, "{}", widest(&nav));
        assert_eq!(
            nav.app.echo_message.as_deref(),
            Some("Fill column 500 (the limit), rows wrap at 53")
        );
        for _ in 0..60 {
            run_command(&mut nav, Command::FillColumnNarrower);
        }
        assert_eq!(nav.app.paragraph_layout.fill_column(), 20);
        assert!(widest(&nav) <= 20);
    }

    #[test]
    fn point_stays_on_its_source_byte_across_the_reflow() {
        let source = text();
        let byte = source.find("alpha alpha alpha").unwrap() + 24;
        let mut nav = navigation("point.org", &source, 100);
        nav.app.put_character_point(byte);
        let before = nav.app.character_hit().unwrap().byte;
        assert_eq!(before, byte);
        run_command(&mut nav, Command::FillColumnNarrower);
        run_command(&mut nav, Command::FillColumnNarrower);
        assert_eq!(nav.app.character_hit().unwrap().byte, byte);
    }

    #[test]
    fn another_window_of_the_buffer_follows_the_override() {
        let mut nav = navigation("shared.org", &text(), 100);
        let mut peer = nav.app.attached_view(100, 30, None);
        run_command(&mut nav, Command::FillColumnNarrower);
        peer.refresh_buffer_state();
        assert_eq!(peer.paragraph_layout.fill_column(), 70);
        let late = nav.app.attached_view(100, 30, None);
        assert_eq!(late.paragraph_layout.fill_column(), 70);
    }

    #[test]
    fn the_keys_are_bound_in_document_modes_only() {
        use crate::mode::{MARKDOWN_MODE, ORG_MODE, RUST_MODE};
        use crate::tui::keymap::{Keymap, Resolution};
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let mut map = Keymap::document_defaults();
        for (mode, bound) in [
            (&ORG_MODE, true),
            (&MARKDOWN_MODE, true),
            (&RUST_MODE, false),
        ] {
            map.set_modes(mode, &[], &[]);
            for (key, command) in [
                ('+', Command::FillColumnWider),
                ('-', Command::FillColumnNarrower),
                ('0', Command::FillColumnReset),
            ] {
                map.feed(KeyEvent::new(KeyCode::Char('F'), KeyModifiers::SHIFT));
                let resolved = map.feed(KeyEvent::new(KeyCode::Char(key), KeyModifiers::NONE));
                assert_eq!(resolved == Resolution::Command(command), bound, "{key}");
            }
        }
    }

    #[test]
    fn buffers_without_filled_text_say_so() {
        let mut nav = navigation("log.rs", "fn main() {}\n", 100);
        run_command(&mut nav, Command::FillColumnNarrower);
        assert_eq!(
            nav.app.echo_message.as_deref(),
            Some("This buffer is not filled")
        );
    }
}
