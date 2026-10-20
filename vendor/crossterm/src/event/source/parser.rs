use crate::event::{sys::parse::parse_event, InternalEvent};
use std::collections::VecDeque;

//
// Following `Parser` structure exists for two reasons:
//
//  * mimic anes Parser interface
//  * move the advancing, parsing, ... stuff out of the `try_read` method
//
#[derive(Debug)]
pub(crate) struct Parser {
    buffer: Vec<u8>,
    internal_events: VecDeque<InternalEvent>,
}

impl Default for Parser {
    fn default() -> Self {
        Parser {
            // This buffer is used for -> 1 <- ANSI escape sequence. Are we
            // aware of any ANSI escape sequence that is bigger? Can we make
            // it smaller?
            //
            // Probably not worth spending more time on this as "there's a plan"
            // to use the anes crate parser.
            buffer: Vec::with_capacity(256),
            // TTY_BUFFER_SIZE is 1_024 bytes. How many ANSI escape sequences can
            // fit? What is an average sequence length? Let's guess here
            // and say that the average ANSI escape sequence length is 8 bytes. Thus
            // the buffer size should be 1024/8=128 to avoid additional allocations
            // when processing large amounts of data.
            //
            // There's no need to make it bigger, because when you look at the `try_read`
            // method implementation, all events are consumed before the next TTY_BUFFER
            // is processed -> events pushed.
            internal_events: VecDeque::with_capacity(128),
        }
    }
}

impl Parser {
    pub(crate) fn advance(&mut self, buffer: &[u8], more: bool) {
        for (idx, byte) in buffer.iter().enumerate() {
            let more = idx + 1 < buffer.len() || more;

            self.buffer.push(*byte);

            match parse_event(&self.buffer, more) {
                Ok(Some(ie)) => {
                    self.internal_events.push_back(ie);
                    self.buffer.clear();
                }
                Ok(None) => {
                    // Event can't be parsed, because we don't have enough bytes for
                    // the current sequence. Keep the buffer and process next bytes.
                }
                Err(_) => {
                    // Event can't be parsed (not enough parameters, parameter is not a number, ...).
                    // Clear the buffer and continue with another sequence.
                    self.buffer.clear();
                }
            }
        }
    }
}

impl Iterator for Parser {
    type Item = InternalEvent;

    fn next(&mut self) -> Option<Self::Item> {
        self.internal_events.pop_front()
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
        let capacities = (parser.buffer.capacity(), parser.internal_events.capacity());
        for _ in 0..100 {
            parser.advance(b"\x1b[A\x1b[B\x1b[C\x1b[D", false);
            assert_eq!(parser.by_ref().count(), 4);
        }
        assert_eq!(
            capacities,
            (parser.buffer.capacity(), parser.internal_events.capacity())
        );
    }
}
