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
