//! Copying text out of the viewer, as Emacs's `kill-new`: every copy goes
//! through [`kill_new`], which puts the text on the system clipboard
//! through the presenter (OSC 52) and says so in the echo area. The
//! [`CopyContext`] says what was copied and from where.

use super::{buffer::PointHeading, navigation::Navigation, presenter::ScreenPresenter};
use crate::mode::MajorMode;
use std::{io::Write, path::PathBuf};

/// What kind of text a copy holds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum CopyKind {
    /// An Org link to a place (`core/store-link`).
    Link,
}

impl CopyKind {
    /// The echo area's word for a successful copy of this kind, as Emacs
    /// says "Stored:" for a link.
    fn verb(self) -> &'static str {
        match self {
            Self::Link => "Stored",
        }
    }
}

/// Where a copy came from.
// The kill ring (C391) keeps these with each copy; until then only `kind`
// is read.
#[allow(dead_code)]
pub(super) struct CopyContext {
    pub(super) kind: CopyKind,
    /// The file, for a buffer that shows one.
    pub(super) path: Option<PathBuf>,
    /// The revision of a revision-pinned buffer.
    pub(super) revision: Option<String>,
    /// The buffer's name when it is not its file's path, such as `*log*`.
    pub(super) buffer_name: Option<String>,
    pub(super) mode: &'static MajorMode,
    /// One-based line of point in the file.
    pub(super) line: Option<usize>,
    pub(super) heading: Option<PointHeading>,
}

/// Put `text` on the system clipboard and report it in the echo area.
/// Text too long for the terminal's clipboard sequence is not sent, and
/// the echo area says so.
pub(super) fn kill_new(
    nav: &mut Navigation,
    presenter: &mut ScreenPresenter,
    output: &mut impl Write,
    text: &str,
    context: &CopyContext,
) {
    let sent = presenter.set_clipboard(output, text);
    nav.echo(echo_text(context.kind, text, sent));
}

/// What the echo area (and `*log*`) says about a copy of `text`: the text
/// with its control characters shown as `?`, as a label shows them, so
/// copied text never reaches the terminal as escape sequences.
fn echo_text(kind: CopyKind, text: &str, sent: std::io::Result<bool>) -> String {
    match sent {
        Ok(true) => format!(
            "{}: {}",
            kind.verb(),
            crate::input_safety::sanitize_label(text)
        ),
        Ok(false) => format!(
            "Not copied: {} bytes is too long for the terminal clipboard",
            text.len()
        ),
        Err(error) => format!("Copy failed: {error}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_echo_shows_control_characters_as_question_marks() {
        let text = "[[file:~/f\x1b[7mname\x1b]52;c;eA==\x07.txt]]";
        let echo = echo_text(CopyKind::Link, text, Ok(true));
        assert_eq!(echo, "Stored: [[file:~/f?[7mname?]52;c;eA==?.txt]]");
        assert!(!echo.chars().any(char::is_control));
        assert_eq!(
            echo_text(CopyKind::Link, "x", Ok(false)),
            "Not copied: 1 bytes is too long for the terminal clipboard"
        );
    }
}
