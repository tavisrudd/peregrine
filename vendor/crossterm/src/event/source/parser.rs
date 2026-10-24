use crate::event::{
    ingress::{Parser as StreamingParser, Stamped},
    InternalEvent,
};
use std::{collections::VecDeque, time::Instant};

/// Legacy batch adapter over the one streaming grammar. Native UI injection
/// drains lazily; legacy sources reserve the full physical-read burst once.
pub(crate) struct Parser {
    parser: StreamingParser,
    events: VecDeque<Stamped>,
    times: Option<(Instant, Instant)>,
}
impl Default for Parser {
    fn default() -> Self {
        Self {
            parser: StreamingParser::default(),
            events: VecDeque::with_capacity(1025),
            times: None,
        }
    }
}
impl Parser {
    #[cfg(any(
        test,
        not(feature = "use-dev-tty"),
        all(target_os = "wasi", target_vendor = "wasmer")
    ))]
    pub(crate) fn advance(&mut self, bytes: &[u8], more: bool) {
        self.advance_at(bytes, more, Instant::now());
    }
    pub(crate) fn advance_at(&mut self, mut bytes: &[u8], more: bool, at: Instant) {
        while !bytes.is_empty() {
            let (used, event) = self.parser.advance(bytes, at, more);
            bytes = &bytes[used..];
            if let Some(event) = event {
                assert!(
                    self.events.len() < 1025,
                    "drain events before another physical read"
                );
                self.events.push_back(event);
            }
        }
    }
    pub(crate) fn deadline(&self) -> Option<Instant> {
        self.parser.bare_esc_deadline()
    }
    pub(crate) fn finalize(&mut self, now: Instant) {
        if let Some(event) = self.parser.finalize_bare_esc(now) {
            self.events.push_back(event);
        }
    }
    pub(crate) fn status_time(&mut self, at: Instant) {
        self.times = Some((at, at));
    }
    pub(crate) fn times(&self) -> (Instant, Instant) {
        self.times.unwrap_or_else(|| {
            let now = Instant::now();
            (now, now)
        })
    }
}
impl Iterator for Parser {
    type Item = InternalEvent;
    fn next(&mut self) -> Option<Self::Item> {
        let event = self.events.pop_front()?;
        self.times = Some((event.first_byte_at, event.ready_at));
        Some(event.event)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{Event, KeyCode, KeyEvent, MouseButton, MouseEventKind};

    #[test]
    fn retains_split_unicode_and_terminal_sequences() {
        let mut parser = Parser::default();
        parser.advance(&[0xc3], true);
        assert_eq!(parser.next(), None);
        parser.advance(&[0xa9], false);
        assert_eq!(
            parser.next(),
            Some(InternalEvent::Event(Event::Key(KeyEvent::from(
                KeyCode::Char('é')
            ))))
        );
        parser.advance(b"\x1b[", true);
        assert_eq!(parser.next(), None);
        parser.advance(b"A", false);
        assert_eq!(
            parser.next(),
            Some(InternalEvent::Event(Event::Key(KeyCode::Up.into())))
        );
    }

    #[test]
    fn shares_mouse_paste_and_control_decoding() {
        let mut parser = Parser::default();
        parser.advance(b"\x1b[<0;3;5M\x03", false);
        assert!(
            matches!(parser.next(), Some(InternalEvent::Event(Event::Mouse(event)))
            if event.kind == MouseEventKind::Down(MouseButton::Left) && event.column == 2 && event.row == 4)
        );
        assert!(
            matches!(parser.next(), Some(InternalEvent::Event(Event::Key(event)))
            if event.code == KeyCode::Char('c') && event.modifiers == crate::event::KeyModifiers::CONTROL)
        );
        #[cfg(feature = "bracketed-paste")]
        {
            parser.advance(b"\x1b[200~hello", true);
            assert_eq!(parser.next(), None);
            parser.advance(b"\x1b[201~", false);
            assert_eq!(
                parser.next(),
                Some(InternalEvent::Event(Event::Paste("hello".into())))
            );
        }
    }

    #[test]
    fn decodes_fragmented_in_band_resize_and_keeps_following_input() {
        let mut parser = Parser::default();
        parser.advance(b"\x1b[48;30;", true);
        assert_eq!(parser.next(), None);
        parser.advance(b"100;0;0tx", false);
        assert_eq!(
            parser.next(),
            Some(InternalEvent::Event(Event::Resize(100, 30)))
        );
        assert!(
            matches!(parser.next(), Some(InternalEvent::Event(Event::Key(event))) if event.code == KeyCode::Char('x'))
        );
        parser.advance(b"\x1b[48;0;100;0;0t", false);
        assert_eq!(parser.next(), None);
        parser.advance(b"\x1b[48;30;65536;0;0t", false);
        assert_eq!(parser.next(), None);
    }

    #[test]
    fn warm_key_batches_retain_their_storage() {
        let mut parser = Parser::default();
        let capacity = parser.events.capacity();
        for _ in 0..100 {
            parser.advance(b"\x1b[A\x1b[B\x1b[C\x1b[D", false);
            assert_eq!(parser.by_ref().count(), 4);
        }
        assert_eq!(capacity, parser.events.capacity());
    }
}
