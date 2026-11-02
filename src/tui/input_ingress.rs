//! UI-owned lazy input decoding and bounded retention for filtered queries.
use crossterm::event::{ingress as bridge, Event, InternalEvent};
use std::{
    cell::Cell,
    io,
    rc::Rc,
    time::{Duration, Instant},
};

pub(super) use crossterm::event::ingress::{SourceGuard, Stamped};
pub(super) type Parser = pere_input::Parser<InternalEvent>;
const RETAINED: usize = 128;

#[derive(Clone, Copy, Default)]
pub(in crate::tui) struct Progress {
    pub consumed: u64,
    pub boundary: bool,
    pub retained: bool,
}
pub(super) fn install(
    source: Box<dyn RawSource>,
    escape_window: Duration,
    track: bool,
) -> (SourceGuard, Option<Rc<Cell<Progress>>>) {
    let progress = track.then(|| {
        Rc::new(Cell::new(Progress {
            boundary: true,
            ..Progress::default()
        }))
    });
    let mut reader = Reader::new(source, escape_window);
    reader.progress = progress.clone();
    (
        crossterm::event::ingress::install(Box::new(reader)),
        progress,
    )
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
    consumed: u64,
    overflowed: bool,
    progress: Option<Rc<Cell<Progress>>>,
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
            consumed: 0,
            overflowed: false,
            progress: None,
        }
    }
    fn update_progress(&self) {
        if let Some(progress) = &self.progress {
            progress.set(Progress {
                consumed: self.consumed,
                boundary: !self.overflowed && self.parser.at_boundary(),
                retained: self.count != 0,
            });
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
                if self.progress.is_some() {
                    if let Some(consumed) = self.consumed.checked_add(used as u64) {
                        self.consumed = consumed;
                    } else {
                        self.overflowed = true;
                    }
                    self.update_progress();
                }
                event
            } else {
                None
            };
            if let Some(event) = event {
                let matched = filter(&event.event);
                self.retained[self.count] = Some(event);
                self.count += 1;
                self.update_progress();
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
                    self.update_progress();
                    if self.find(filter).is_some() {
                        return Ok(true);
                    }
                }
                None => {
                    if let Some(event) = self.parser.finalize_bare_esc(Instant::now()) {
                        let matched = filter(&event.event);
                        self.retained[self.count] = Some(event);
                        self.count += 1;
                        self.update_progress();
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
                self.update_progress();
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
#[path = "input_ingress/tests.rs"]
mod tests;
