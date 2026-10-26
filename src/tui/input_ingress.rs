//! UI-owned lazy input decoding and bounded retention for filtered queries.
use crossterm::event::{ingress as bridge, Event, InternalEvent};
use std::{
    io,
    time::{Duration, Instant},
};

pub(super) use crossterm::event::ingress::{SourceGuard, Stamped};
pub(super) type Parser = ov_input::Parser<InternalEvent>;
const RETAINED: usize = 128;

pub(super) fn install(source: Box<dyn RawSource>, escape_window: Duration) -> SourceGuard {
    crossterm::event::ingress::install(Box::new(Reader::new(source, escape_window)))
}

/// One physical read, or a terminal status record. Data is in the supplied slice.
pub enum Chunk {
    Data {
        len: usize,
        at: Instant,
        more: bool,
    },
    Resize {
        width: u16,
        height: u16,
        at: Instant,
    },
}

/// Installed only on the UI thread. Cursor waits may ignore worker readiness,
/// but must preserve the outer collection latch in their transport owner.
pub trait RawSource {
    fn read(
        &mut self,
        bytes: &mut [u8; 1024],
        timeout: Option<Duration>,
        query: bool,
    ) -> io::Result<Option<Chunk>>;
}

struct Reader {
    source: Box<dyn RawSource>,
    parser: Parser,
    bytes: [u8; 1024],
    cursor: usize,
    len: usize,
    at: Instant,
    more: bool,
    retained: [Option<Stamped>; RETAINED],
    count: usize,
}
impl Reader {
    fn new(source: Box<dyn RawSource>, escape_window: Duration) -> Self {
        Self {
            source,
            parser: Parser::with_escape_window(escape_window),
            bytes: [0; 1024],
            cursor: 0,
            len: 0,
            at: Instant::now(),
            more: false,
            retained: std::array::from_fn(|_| None),
            count: 0,
        }
    }
    fn find<F: Fn(&InternalEvent) -> bool + ?Sized>(&self, filter: &F) -> Option<usize> {
        self.retained[..self.count]
            .iter()
            .position(|event| filter(&event.as_ref().unwrap().event))
    }
    fn poll_matching<F: Fn(&InternalEvent) -> bool + ?Sized>(
        &mut self,
        timeout: Option<Duration>,
        filter: &F,
        query: bool,
    ) -> io::Result<bool> {
        if self.find(filter).is_some() {
            return Ok(true);
        }
        let until = timeout.map(|timeout| Instant::now() + timeout);
        loop {
            // Abort before reading an event that cannot be retained. Existing
            // cursor query handling maps false to its timeout/fallback.
            if self.count == RETAINED {
                return Ok(false);
            }
            let event = if self.cursor < self.len {
                let (used, event) =
                    self.parser
                        .advance(&self.bytes[self.cursor..self.len], self.at, self.more);
                self.cursor += used;
                event
            } else {
                None
            };
            if let Some(event) = event {
                let matched = filter(&event.event);
                self.retained[self.count] = Some(event);
                self.count += 1;
                if matched {
                    return Ok(true);
                }
                continue;
            }
            if self.cursor < self.len {
                continue;
            }
            let now = Instant::now();
            let remaining = until.map(|until| until.saturating_duration_since(now));
            let remaining = match self.parser.bare_esc_deadline() {
                Some(due) => Some(
                    remaining
                        .unwrap_or(Duration::MAX)
                        .min(due.saturating_duration_since(now)),
                ),
                None => remaining,
            };
            match self.source.read(&mut self.bytes, remaining, query)? {
                Some(Chunk::Data { len, at, more }) => {
                    self.len = len;
                    self.cursor = 0;
                    self.at = at;
                    self.more = more;
                }
                Some(Chunk::Resize { width, height, at }) => {
                    self.retained[self.count] = Some(Stamped::new(
                        InternalEvent::Event(Event::Resize(width, height)),
                        at,
                    ));
                    self.count += 1;
                    if self.find(filter).is_some() {
                        return Ok(true);
                    }
                }
                None => {
                    if let Some(event) = self.parser.finalize_bare_esc(Instant::now()) {
                        let matched = filter(&event.event);
                        self.retained[self.count] = Some(event);
                        self.count += 1;
                        if matched {
                            return Ok(true);
                        }
                        continue;
                    }
                    return Ok(false);
                }
            }
            if until.is_some_and(|until| Instant::now() >= until) && self.cursor == self.len {
                return Ok(false);
            }
        }
    }
    fn read_matching<F: Fn(&InternalEvent) -> bool + ?Sized>(
        &mut self,
        filter: &F,
        query: bool,
    ) -> io::Result<Stamped> {
        loop {
            if let Some(index) = self.find(filter) {
                let event = self.retained[index].take().unwrap();
                for next in index + 1..self.count {
                    self.retained[next - 1] = self.retained[next].take();
                }
                self.count -= 1;
                return Ok(event);
            }
            if !self.poll_matching(None, filter, query)? {
                return Err(io::ErrorKind::Interrupted.into());
            }
        }
    }
}

impl bridge::Reader for Reader {
    fn poll(
        &mut self,
        timeout: Option<Duration>,
        selection: bridge::Selection<'_>,
    ) -> io::Result<bool> {
        match selection {
            bridge::Selection::Events => {
                self.poll_matching(timeout, &bridge::is_public_event, false)
            }
            bridge::Selection::Filtered { predicate, query } => {
                self.poll_matching(timeout, predicate, query)
            }
        }
    }
    fn read(&mut self, selection: bridge::Selection<'_>) -> io::Result<Stamped> {
        match selection {
            bridge::Selection::Events => self.read_matching(&bridge::is_public_event, false),
            bridge::Selection::Filtered { predicate, query } => {
                self.read_matching(predicate, query)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    type Parser = ov_input::BatchParser<InternalEvent>;
    use crossterm::event::{Event, KeyCode, KeyEvent, MouseButton, MouseEventKind};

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
            if event.code == KeyCode::Char('c') && event.modifiers == crossterm::event::KeyModifiers::CONTROL)
        );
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
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                parser.advance(b"\x1b[A\x1b[B\x1b[C\x1b[D", false);
                assert_eq!(parser.by_ref().count(), 4);
            }
        });
        assert_eq!(allocations, 0);
    }
}
