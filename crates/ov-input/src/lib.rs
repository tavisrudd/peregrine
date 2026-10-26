//! Bounded streaming terminal decoding shared by direct and listener inputs.
//! Only bracketed-paste payloads grow; transports retain unread bytes and clocks.
use std::{
    collections::VecDeque,
    io,
    time::{Duration, Instant},
};

pub const DEFAULT_ESCAPE_WINDOW: Duration = Duration::from_millis(10);
const SEQUENCE: usize = 256;

/// Terminal recognition supplied by the terminal library.
pub trait Grammar: Sized {
    fn parse(bytes: &[u8], more: bool) -> io::Result<Option<Self>>;
    fn escape() -> Self;
    fn paste(text: String) -> Option<Self>;
}

/// A decoded event and its physical-read provenance.
#[derive(Debug)]
pub struct Stamped<E> {
    pub event: E,
    pub first_byte_at: Instant,
    pub ready_at: Instant,
}
impl<E> Stamped<E> {
    pub fn new(event: E, at: Instant) -> Self {
        Self {
            event,
            first_byte_at: at,
            ready_at: at,
        }
    }
}

/// The caller retains unread bytes; one call emits at most one event.
pub struct Parser<E> {
    sequence: [u8; SEQUENCE],
    len: usize,
    first: Option<Instant>,
    discard: bool,
    paste: Option<Vec<u8>>,
    escape_window: Duration,
    grammar: std::marker::PhantomData<E>,
}
impl<E> Default for Parser<E> {
    fn default() -> Self {
        Self {
            sequence: [0; SEQUENCE],
            len: 0,
            first: None,
            discard: false,
            paste: None,
            escape_window: DEFAULT_ESCAPE_WINDOW,
            grammar: std::marker::PhantomData,
        }
    }
}
impl<E: Grammar> Parser<E> {
    pub fn with_escape_window(escape_window: Duration) -> Self {
        Self {
            escape_window,
            ..Self::default()
        }
    }

    pub fn bare_esc_deadline(&self) -> Option<Instant> {
        (self.len == 1 && self.sequence[0] == 0x1b)
            .then(|| self.first.unwrap() + self.escape_window)
    }

    /// Never finalizes a recognized partial CSI, SS3, UTF-8 or paste.
    pub fn finalize_bare_esc(&mut self, now: Instant) -> Option<Stamped<E>> {
        let deadline = self.bare_esc_deadline()?;
        if now < deadline {
            return None;
        }
        let first_byte_at = self.first.take().unwrap();
        self.len = 0;
        Some(Stamped {
            event: E::escape(),
            first_byte_at,
            ready_at: deadline,
        })
    }

    pub fn advance(
        &mut self,
        bytes: &[u8],
        at: Instant,
        more: bool,
    ) -> (usize, Option<Stamped<E>>) {
        // Resolve a bare Esc chronologically before feeding a later read.
        if let Some(event) = self.finalize_bare_esc(at) {
            return (0, Some(event));
        }
        for (index, &byte) in bytes.iter().enumerate() {
            if self.discard {
                if (0x40..=0x7e).contains(&byte) {
                    self.discard = false;
                }
                continue;
            }
            if let Some(payload) = &mut self.paste {
                payload.push(byte);
                if payload.ends_with(b"\x1b[201~") {
                    payload.truncate(payload.len() - 6);
                    let payload = self.paste.take().unwrap();
                    let text = match String::from_utf8(payload) {
                        Ok(text) => text,
                        Err(error) => String::from_utf8_lossy(error.as_bytes()).into_owned(),
                    };
                    let first_byte_at = self.first.take().unwrap();
                    return (
                        index + 1,
                        E::paste(text).map(|event| Stamped {
                            event,
                            first_byte_at,
                            ready_at: at,
                        }),
                    );
                }
                continue;
            }
            // Alt folding belongs to the UI decoder. Separating ordinary
            // lookahead also preserves its completion time across split UTF-8.
            if self.len == 1 && self.sequence[0] == 0x1b && !matches!(byte, b'[' | b'O' | 0x1b) {
                let first_byte_at = self.first.take().unwrap();
                self.len = 0;
                return (index, Some(Stamped::new(E::escape(), first_byte_at)));
            }
            if self.len == SEQUENCE {
                self.len = 0;
                self.first = None;
                self.discard = !(0x40..=0x7e).contains(&byte);
                continue;
            }
            if self.len == 0 {
                self.first = Some(at);
            }
            self.sequence[self.len] = byte;
            self.len += 1;
            if &self.sequence[..self.len] == b"\x1b[200~" {
                self.paste = Some(Vec::new());
                self.len = 0;
                continue;
            }
            match E::parse(&self.sequence[..self.len], index + 1 < bytes.len() || more) {
                Ok(Some(event)) => {
                    self.len = 0;
                    return (
                        index + 1,
                        Some(Stamped {
                            event,
                            first_byte_at: self.first.take().unwrap(),
                            ready_at: at,
                        }),
                    );
                }
                Ok(None) => (),
                Err(_) => {
                    self.len = 0;
                    self.first = None;
                }
            }
        }
        (bytes.len(), None)
    }
}

/// Direct-source batch adapter over the one streaming grammar. UI injection
/// drains lazily; direct sources reserve the full physical-read burst once.
pub struct BatchParser<E> {
    parser: Parser<E>,
    events: VecDeque<Stamped<E>>,
    times: Option<(Instant, Instant)>,
}
impl<E> Default for BatchParser<E> {
    fn default() -> Self {
        Self {
            parser: Parser::default(),
            events: VecDeque::with_capacity(1025),
            times: None,
        }
    }
}
impl<E: Grammar> BatchParser<E> {
    pub fn with_escape_window(escape_window: Duration) -> Self {
        Self {
            parser: Parser::with_escape_window(escape_window),
            events: VecDeque::with_capacity(1025),
            times: None,
        }
    }

    pub fn advance(&mut self, bytes: &[u8], more: bool) {
        self.advance_at(bytes, more, Instant::now());
    }
    pub fn advance_at(&mut self, mut bytes: &[u8], more: bool, at: Instant) {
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
    pub fn deadline(&self) -> Option<Instant> {
        self.parser.bare_esc_deadline()
    }
    pub fn finalize(&mut self, now: Instant) {
        if let Some(event) = self.parser.finalize_bare_esc(now) {
            self.events.push_back(event);
        }
    }
    pub fn status_time(&mut self, at: Instant) {
        self.times = Some((at, at));
    }
    pub fn times(&self) -> (Instant, Instant) {
        self.times.unwrap_or_else(|| {
            let now = Instant::now();
            (now, now)
        })
    }
}
impl<E> Iterator for BatchParser<E> {
    type Item = E;
    fn next(&mut self) -> Option<Self::Item> {
        let event = self.events.pop_front()?;
        self.times = Some((event.first_byte_at, event.ready_at));
        Some(event.event)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Event;
    impl Grammar for Event {
        fn parse(_: &[u8], _: bool) -> io::Result<Option<Self>> {
            Ok(None)
        }
        fn escape() -> Self {
            Self
        }
        fn paste(_: String) -> Option<Self> {
            None
        }
    }

    #[test]
    fn parser_constructors_apply_the_configured_bare_escape_window() {
        let at = Instant::now();
        let mut parser = Parser::<Event>::with_escape_window(Duration::from_millis(37));
        assert_eq!(parser.advance(b"\x1b", at, false).0, 1);
        assert_eq!(
            parser.bare_esc_deadline(),
            Some(at + Duration::from_millis(37))
        );

        let mut batch = BatchParser::<Event>::with_escape_window(Duration::ZERO);
        batch.advance_at(b"\x1b", false, at);
        assert_eq!(batch.deadline(), Some(at));
        batch.finalize(at);
        assert!(batch.next().is_some());
    }
}
