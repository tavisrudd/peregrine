//! The one place terminal input is read: `poll` and `read` here replace
//! crossterm's, so every wait and every read in the event loop sees the same
//! decoded events.
//!
//! Terminals send Alt as a bare ESC before the key, and some send an arrow as
//! `ESC ESC [ C`. crossterm turns the second ESC of that into its own Esc
//! event and then types `[` and `C`, so the viewer folds them back: an Esc
//! followed within [`ESC_WINDOW`] by a plain key becomes that key with Alt
//! (Emacs's ESC prefix), and Esc, `[` or `O`, and an arrow letter become the
//! arrow with Alt. An Esc with nothing after it in the window stays Esc.
//!
//! The window is the only lag this adds, and only to a lone Esc. A terminal
//! writes the bytes of one key together, and tmux delivers them in one read,
//! so they are already queued when the Esc is read. The short wait covers
//! a sequence split across packets (SSH, a phone keyboard).

use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use std::{
    collections::VecDeque,
    io,
    sync::{Mutex, PoisonError},
    time::Duration,
};

/// How long a lone Esc waits for the rest of an Alt key. Shorter than a
/// frame, so Esc still feels instant, and longer than the gap between the
/// packets of one key.
pub(super) const ESC_WINDOW: Duration = Duration::from_millis(10);

/// Where events come from: crossterm, or a script in tests.
pub(super) trait Source {
    fn poll(&mut self, timeout: Duration) -> io::Result<bool>;
    fn read(&mut self) -> io::Result<Event>;
}

struct Terminal;

impl Source for Terminal {
    fn poll(&mut self, timeout: Duration) -> io::Result<bool> {
        event::poll(timeout)
    }

    fn read(&mut self) -> io::Result<Event> {
        event::read()
    }
}

/// Events read ahead of the caller and not part of an Alt key, in order.
#[derive(Default)]
pub(super) struct Decoder {
    pending: VecDeque<Event>,
}

static DECODER: Mutex<Decoder> = Mutex::new(Decoder {
    pending: VecDeque::new(),
});

/// Whether an event is ready within `timeout`, like `crossterm::event::poll`.
pub(super) fn poll(timeout: Duration) -> io::Result<bool> {
    DECODER
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .poll(&mut Terminal, timeout)
}

/// The next event, like `crossterm::event::read`.
pub(super) fn read() -> io::Result<Event> {
    DECODER
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .read(&mut Terminal)
}

fn press(event: &Event) -> Option<KeyEvent> {
    match event {
        Event::Key(key) if key.kind != KeyEventKind::Release => Some(*key),
        _ => None,
    }
}

/// The arrow or edge key an `ESC ESC [ X` or `ESC ESC O X` spells.
fn arrow(letter: KeyEvent) -> Option<KeyCode> {
    let KeyCode::Char(letter) = letter.code else {
        return None;
    };
    Some(match letter {
        'A' => KeyCode::Up,
        'B' => KeyCode::Down,
        'C' => KeyCode::Right,
        'D' => KeyCode::Left,
        'H' => KeyCode::Home,
        'F' => KeyCode::End,
        _ => return None,
    })
}

impl Decoder {
    pub(super) fn poll(&mut self, source: &mut impl Source, timeout: Duration) -> io::Result<bool> {
        Ok(!self.pending.is_empty() || source.poll(timeout)?)
    }

    pub(super) fn read(&mut self, source: &mut impl Source) -> io::Result<Event> {
        let first = match self.pending.pop_front() {
            Some(event) => event,
            None => source.read()?,
        };
        match press(&first) {
            Some(key) if key.code == KeyCode::Esc && key.modifiers.is_empty() => {
                self.fold_alt(first, source)
            }
            _ => Ok(first),
        }
    }

    /// `esc` was just read: fold what follows it into Alt, or give it back
    /// unchanged and keep what was read for the next reads.
    fn fold_alt(&mut self, esc: Event, source: &mut impl Source) -> io::Result<Event> {
        let Some(second) = self.next_within_window(source)? else {
            return Ok(esc);
        };
        let Some(key) = press(&second) else {
            self.pending.push_front(second);
            return Ok(esc);
        };
        if key.code == KeyCode::Esc || key.modifiers.contains(KeyModifiers::ALT) {
            self.pending.push_front(second);
            return Ok(esc);
        }
        if matches!(key.code, KeyCode::Char('[' | 'O')) && key.modifiers.is_empty() {
            let Some(third) = self.next_within_window(source)? else {
                self.pending.push_front(second);
                return Ok(esc);
            };
            if let Some(code) = press(&third).and_then(arrow) {
                return Ok(Event::Key(KeyEvent::new_with_kind(
                    code,
                    KeyModifiers::ALT,
                    KeyEventKind::Press,
                )));
            }
            self.pending.push_front(third);
            self.pending.push_front(second);
            return Ok(esc);
        }
        Ok(Event::Key(KeyEvent::new_with_kind(
            key.code,
            key.modifiers | KeyModifiers::ALT,
            key.kind,
        )))
    }

    /// The next event if one is queued or arrives within [`ESC_WINDOW`].
    fn next_within_window(&mut self, source: &mut impl Source) -> io::Result<Option<Event>> {
        if let Some(event) = self.pending.pop_front() {
            return Ok(Some(event));
        }
        if source.poll(ESC_WINDOW)? {
            return source.read().map(Some);
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Events that are all ready at once, as one terminal read delivers them.
    struct Script(VecDeque<Event>);

    impl Source for Script {
        fn poll(&mut self, _: Duration) -> io::Result<bool> {
            Ok(!self.0.is_empty())
        }

        fn read(&mut self) -> io::Result<Event> {
            Ok(self.0.pop_front().expect("read with nothing ready"))
        }
    }

    fn key(code: KeyCode, modifiers: KeyModifiers) -> Event {
        Event::Key(KeyEvent::new(code, modifiers))
    }

    fn esc() -> Event {
        key(KeyCode::Esc, KeyModifiers::NONE)
    }

    fn ch(c: char) -> Event {
        key(KeyCode::Char(c), KeyModifiers::NONE)
    }

    /// Everything the decoder yields for `input`.
    fn decode(input: Vec<Event>) -> Vec<Event> {
        let mut source = Script(input.into());
        let mut decoder = Decoder::default();
        let mut out = Vec::new();
        while decoder.poll(&mut source, Duration::ZERO).unwrap() {
            out.push(decoder.read(&mut source).unwrap());
        }
        out
    }

    #[test]
    fn esc_then_bracket_and_arrow_letter_is_alt_arrow() {
        // What crossterm yields for `ESC ESC [ C`.
        let shifted_c = key(KeyCode::Char('C'), KeyModifiers::SHIFT);
        assert_eq!(
            decode(vec![esc(), ch('['), shifted_c]),
            vec![key(KeyCode::Right, KeyModifiers::ALT)]
        );
        assert_eq!(
            decode(vec![
                esc(),
                ch('O'),
                key(KeyCode::Char('D'), KeyModifiers::SHIFT)
            ]),
            vec![key(KeyCode::Left, KeyModifiers::ALT)]
        );
    }

    #[test]
    fn esc_then_a_plain_key_is_that_key_with_alt() {
        assert_eq!(
            decode(vec![esc(), ch('x')]),
            vec![key(KeyCode::Char('x'), KeyModifiers::ALT)]
        );
        assert_eq!(
            decode(vec![esc(), key(KeyCode::Right, KeyModifiers::NONE)]),
            vec![key(KeyCode::Right, KeyModifiers::ALT)]
        );
    }

    #[test]
    fn a_lone_esc_stays_esc() {
        assert_eq!(decode(vec![esc()]), vec![esc()]);
    }

    #[test]
    fn what_does_not_fold_is_returned_in_order() {
        let resize = Event::Resize(80, 24);
        assert_eq!(decode(vec![esc(), resize.clone()]), vec![esc(), resize]);
        assert_eq!(decode(vec![esc(), esc()]), vec![esc(), esc()]);
        assert_eq!(
            decode(vec![esc(), ch('['), ch('q')]),
            vec![esc(), ch('['), ch('q')]
        );
        assert_eq!(decode(vec![esc(), ch('[')]), vec![esc(), ch('[')]);
        let alt_x = key(KeyCode::Char('x'), KeyModifiers::ALT);
        assert_eq!(decode(vec![esc(), alt_x.clone()]), vec![esc(), alt_x]);
    }

    #[test]
    fn a_key_after_a_folded_alt_key_is_left_alone() {
        assert_eq!(
            decode(vec![esc(), ch('x'), ch('y')]),
            vec![key(KeyCode::Char('x'), KeyModifiers::ALT), ch('y')]
        );
    }

    #[test]
    fn poll_sees_events_read_ahead() {
        let mut source = Script(vec![esc(), ch('[')].into());
        let mut decoder = Decoder::default();
        assert_eq!(decoder.read(&mut source).unwrap(), esc());
        assert!(decoder
            .poll(&mut Script(VecDeque::new()), Duration::ZERO)
            .unwrap());
        assert_eq!(decoder.read(&mut Script(VecDeque::new())).unwrap(), ch('['));
    }
}
