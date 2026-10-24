//! Shared bounded decoder for direct terminal reads and UI-owned raw streams.
//! Only bracketed-paste payloads may grow. The transport supplies read times;
//! decoding and cursor-query retention never replace those timestamps.

use super::{filter::Filter, sys::parse::parse_event, Event, InternalEvent, KeyCode};
use std::{
    cell::RefCell,
    io,
    marker::PhantomData,
    rc::Rc,
    time::{Duration, Instant},
};

const ESC_WINDOW: Duration = Duration::from_millis(10);
const SEQUENCE: usize = 256;
const RETAINED: usize = 128;

pub use super::StampedInternalEvent as Stamped;

/// The caller retains unread bytes; one call emits at most one event.
pub struct Parser {
    sequence: [u8; SEQUENCE],
    len: usize,
    first: Option<Instant>,
    discard: bool,
    paste: Option<Vec<u8>>,
}
impl Default for Parser {
    fn default() -> Self {
        Self {
            sequence: [0; SEQUENCE],
            len: 0,
            first: None,
            discard: false,
            paste: None,
        }
    }
}
impl Parser {
    pub fn bare_esc_deadline(&self) -> Option<Instant> {
        (self.len == 1 && self.sequence[0] == 0x1b).then(|| self.first.unwrap() + ESC_WINDOW)
    }

    /// Never finalizes a recognized partial CSI, SS3, UTF-8 or paste.
    pub fn finalize_bare_esc(&mut self, now: Instant) -> Option<Stamped> {
        let deadline = self.bare_esc_deadline()?;
        if now < deadline {
            return None;
        }
        let first_byte_at = self.first.take().unwrap();
        self.len = 0;
        Some(Stamped {
            event: InternalEvent::Event(Event::Key(KeyCode::Esc.into())),
            first_byte_at,
            ready_at: deadline,
        })
    }

    pub fn advance(&mut self, bytes: &[u8], at: Instant, more: bool) -> (usize, Option<Stamped>) {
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
                    return (
                        index + 1,
                        Some(Stamped {
                            event: InternalEvent::Event(Event::Paste(text)),
                            first_byte_at: self.first.take().unwrap(),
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
                return (
                    index,
                    Some(Stamped::new(
                        InternalEvent::Event(Event::Key(KeyCode::Esc.into())),
                        first_byte_at,
                    )),
                );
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
            match parse_event(&self.sequence[..self.len], index + 1 < bytes.len() || more) {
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

/// Authoritative result-owner coverage, borrowed only for this wait call.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResultReadiness {
    Ready,
    Empty,
    Uncovered,
    /// The caller can identify its opaque owner without allocating a label.
    UncoveredOwner(&'static str),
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
    fn read_checked(
        &mut self,
        bytes: &mut [u8; 1024],
        timeout: Option<Duration>,
        query: bool,
        _ready: &mut dyn FnMut() -> ResultReadiness,
    ) -> io::Result<Option<Chunk>> {
        self.read(bytes, timeout, query)
    }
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
    fn new(source: Box<dyn RawSource>) -> Self {
        Self {
            source,
            parser: Parser::default(),
            bytes: [0; 1024],
            cursor: 0,
            len: 0,
            at: Instant::now(),
            more: false,
            retained: std::array::from_fn(|_| None),
            count: 0,
        }
    }
    fn find(&self, filter: &impl Filter) -> Option<usize> {
        self.retained[..self.count]
            .iter()
            .position(|event| filter.eval(&event.as_ref().unwrap().event))
    }
    fn poll(&mut self, timeout: Option<Duration>, filter: &impl Filter) -> io::Result<bool> {
        self.poll_checked(timeout, filter, &mut || ResultReadiness::Uncovered)
    }
    fn poll_checked(
        &mut self,
        timeout: Option<Duration>,
        filter: &impl Filter,
        ready: &mut dyn FnMut() -> ResultReadiness,
    ) -> io::Result<bool> {
        if self.find(filter).is_some() {
            return Ok(true);
        }
        let until = timeout.map(|timeout| Instant::now() + timeout);
        let query = filter.eval(&InternalEvent::CursorPosition(0, 0));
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
                let matched = filter.eval(&event.event);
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
            match self
                .source
                .read_checked(&mut self.bytes, remaining, query, ready)?
            {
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
                        let matched = filter.eval(&event.event);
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
    fn read(&mut self, filter: &impl Filter) -> io::Result<Stamped> {
        loop {
            if let Some(index) = self.find(filter) {
                let event = self.retained[index].take().unwrap();
                for next in index + 1..self.count {
                    self.retained[next - 1] = self.retained[next].take();
                }
                self.count -= 1;
                return Ok(event);
            }
            if !self.poll(None, filter)? {
                return Err(io::ErrorKind::Interrupted.into());
            }
        }
    }
}
thread_local! { static READER: RefCell<Option<Reader>> = const { RefCell::new(None) }; }

/// Owns the UI-only injection. It cannot be moved to another thread.
pub struct SourceGuard(PhantomData<Rc<()>>);
pub fn install(source: Box<dyn RawSource>) -> SourceGuard {
    READER.with(|reader| {
        let mut reader = reader.borrow_mut();
        assert!(reader.is_none());
        *reader = Some(Reader::new(source));
    });
    SourceGuard(PhantomData)
}
impl Drop for SourceGuard {
    fn drop(&mut self) {
        READER.with(|reader| {
            reader.borrow_mut().take();
        });
    }
}
pub(crate) fn poll(timeout: Option<Duration>, filter: &impl Filter) -> Option<io::Result<bool>> {
    READER.with(|reader| {
        reader
            .borrow_mut()
            .as_mut()
            .map(|reader| reader.poll(timeout, filter))
    })
}
pub(crate) fn poll_checked(
    timeout: Option<Duration>,
    filter: &impl Filter,
    ready: &mut dyn FnMut() -> ResultReadiness,
) -> Option<io::Result<bool>> {
    READER.with(|reader| {
        reader
            .borrow_mut()
            .as_mut()
            .map(|reader| reader.poll_checked(timeout, filter, ready))
    })
}
pub(crate) fn read(filter: &impl Filter) -> Option<io::Result<Stamped>> {
    READER.with(|reader| {
        reader
            .borrow_mut()
            .as_mut()
            .map(|reader| reader.read(filter))
    })
}
