//! Narrow bridge to the application's shared decoder and injected UI reader.
pub use super::StampedInternalEvent as Stamped;
use super::{filter::Filter, sys::parse::parse_event, Event, InternalEvent, KeyCode};
use std::{cell::RefCell, io, marker::PhantomData, rc::Rc, time::Duration};

impl pere_input::Grammar for InternalEvent {
    #[inline]
    fn parse(bytes: &[u8], more: bool) -> io::Result<Option<Self>> {
        parse_event(bytes, more)
    }
    #[inline]
    fn escape() -> Self {
        Self::Event(Event::Key(KeyCode::Esc.into()))
    }
    #[inline]
    fn paste(text: String) -> Option<Self> {
        #[cfg(feature = "bracketed-paste")]
        {
            Some(Self::Event(Event::Paste(text)))
        }
        #[cfg(not(feature = "bracketed-paste"))]
        {
            let _ = text;
            None
        }
    }
}

/// Select once at the bridge, preserving static dispatch for ordinary events.
#[derive(Clone, Copy)]
pub enum Selection<'a> {
    Events,
    Filtered {
        predicate: &'a dyn Fn(&InternalEvent) -> bool,
        query: bool,
    },
}

/// The one public-event predicate, also used by the private terminal reader.
#[inline]
pub fn is_public_event(event: &InternalEvent) -> bool {
    super::filter::EventFilter.eval(event)
}

/// A UI-owned reader; crossterm retains ownership of query policy and transport.
pub trait Reader {
    fn poll(&mut self, timeout: Option<Duration>, selection: Selection<'_>) -> io::Result<bool>;
    fn read(&mut self, selection: Selection<'_>) -> io::Result<Stamped>;
}
thread_local! { static READER: RefCell<Option<Box<dyn Reader>>> = const { RefCell::new(None) }; }

/// Owns the UI-only injection. It cannot be moved to another thread.
pub struct SourceGuard(PhantomData<Rc<()>>);
pub fn install(source: Box<dyn Reader>) -> SourceGuard {
    READER.with(|reader| {
        let mut reader = reader.borrow_mut();
        assert!(reader.is_none());
        *reader = Some(source);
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
fn with_reader<T>(
    filter: &impl Filter,
    work: impl FnOnce(&mut dyn Reader, Selection<'_>) -> T,
) -> Option<T> {
    READER.with(|reader| {
        reader.borrow_mut().as_mut().map(|reader| {
            let predicate = |event: &InternalEvent| filter.eval(event);
            let selection = if filter.public_events() {
                Selection::Events
            } else {
                Selection::Filtered {
                    predicate: &predicate,
                    query: filter.eval(&InternalEvent::CursorPosition(0, 0)),
                }
            };
            work(reader.as_mut(), selection)
        })
    })
}
pub(crate) fn poll(timeout: Option<Duration>, filter: &impl Filter) -> Option<io::Result<bool>> {
    with_reader(filter, |reader, selection| reader.poll(timeout, selection))
}
pub(crate) fn read(filter: &impl Filter) -> Option<io::Result<Stamped>> {
    with_reader(filter, |reader, selection| reader.read(selection))
}
