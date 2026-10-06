//! A minibuffer read of one line of text, as Emacs's `read-string`: a
//! labelled prompt under the window with the shared minibuffer editing keys
//! (`core/minibuffer-mode`). `RET` accepts the text and `ESC` or `C-g`
//! cancels. What the text is for is a [`Purpose`]; the caller acts on it.

use super::buffer::{PickerPanel, PickerRows};
use super::{
    canvas::Canvas,
    search_ui::draw_query_prompt,
    source_view::{self, SourceView},
    window::FrameLayout,
    App, SEARCH_PROMPT_STYLE,
};
use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};

/// What the text read is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Purpose {
    /// The other answer to the survey question that starts at this byte.
    SurveyOther { question: usize },
    /// The fill column of the buffer on screen (`core/set-fill-column`).
    FillColumn,
}

pub(super) struct TextPrompt {
    label: &'static str,
    text: String,
    cursor: usize,
    pub(super) purpose: Purpose,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Action {
    Keep,
    Cancel,
    Accept(String),
}

impl TextPrompt {
    /// A prompt labelled `label`, its text prefilled with `initial` and the
    /// cursor at its end.
    pub(super) fn new(label: &'static str, initial: String, purpose: Purpose) -> Self {
        Self {
            label,
            cursor: initial.len(),
            text: initial,
            purpose,
        }
    }

    /// Reserve the prompt row under the window, as the pickers do.
    pub(super) fn open(app: &mut App, source_view: &mut Option<SourceView>) {
        let rows = Some(PickerRows {
            rows: 0,
            contents_only: false,
            current_line: false,
        });
        match source_view {
            Some(view) => view.set_picker(rows),
            None => app.set_picker(rows),
        }
    }

    /// Give the prompt row back to the window.
    pub(super) fn close(app: &mut App, source_view: &mut Option<SourceView>) {
        app.set_picker(None);
        if let Some(view) = source_view {
            view.set_picker(None);
        }
    }

    #[cfg(test)]
    pub(super) fn text(&self) -> &str {
        &self.text
    }

    pub(super) fn handle(&mut self, input: &Event) -> Action {
        let Event::Key(key) = input else {
            return Action::Keep;
        };
        if key.kind == KeyEventKind::Release {
            return Action::Keep;
        }
        if key.code == KeyCode::Esc
            || key.modifiers == KeyModifiers::CONTROL && key.code == KeyCode::Char('g')
        {
            return Action::Cancel;
        }
        if key.code == KeyCode::Enter {
            return Action::Accept(std::mem::take(&mut self.text));
        }
        source_view::edit_query(&mut self.text, &mut self.cursor, *key);
        Action::Keep
    }

    pub(super) fn draw(&self, canvas: &mut Canvas, layout: FrameLayout) {
        let panel = layout.panel;
        let label = format!("{SEARCH_PROMPT_STYLE}{}\x1b[0m ", self.label);
        draw_query_prompt(
            &mut canvas.region(panel.prompt),
            0,
            &label,
            &self.text,
            self.cursor,
            panel.prompt.width,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyEvent;

    fn key(code: KeyCode, modifiers: KeyModifiers) -> Event {
        Event::Key(KeyEvent::new(code, modifiers))
    }

    #[test]
    fn edits_the_prefilled_text_and_accepts_or_cancels() {
        let purpose = Purpose::SurveyOther { question: 3 };
        let mut prompt = TextPrompt::new("Other answer:", "keep".into(), purpose);
        for ch in " it".chars() {
            assert_eq!(
                prompt.handle(&key(KeyCode::Char(ch), KeyModifiers::NONE)),
                Action::Keep
            );
        }
        prompt.handle(&key(KeyCode::Backspace, KeyModifiers::NONE));
        assert_eq!(
            prompt.handle(&key(KeyCode::Enter, KeyModifiers::NONE)),
            Action::Accept("keep i".into())
        );
        let mut prompt = TextPrompt::new("Other answer:", String::new(), purpose);
        assert_eq!(
            prompt.handle(&key(KeyCode::Char('g'), KeyModifiers::CONTROL)),
            Action::Cancel
        );
    }
}
