//! Narrow bridge to the application's shared decoder and injected UI reader.
pub use super::StampedInternalEvent as Stamped;
use super::{filter::Filter, sys::parse::parse_event, Event, InternalEvent, KeyCode};
use std::{cell::RefCell, io, marker::PhantomData, rc::Rc, time::Duration};

impl ov_input::Grammar for InternalEvent {
    fn parse(bytes: &[u8], more: bool) -> io::Result<Option<Self>> {
        parse_event(bytes, more)
    }
    fn escape() -> Self {
        Self::Event(Event::Key(KeyCode::Esc.into()))
    }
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

/// A UI-owned reader; crossterm retains ownership of query policy and transport.
pub trait Reader {
    fn poll(
        &mut self,
        timeout: Option<Duration>,
        filter: &dyn Fn(&InternalEvent) -> bool,
        query: bool,
    ) -> io::Result<bool>;
    fn read(&mut self, filter: &dyn Fn(&InternalEvent) -> bool, query: bool)
        -> io::Result<Stamped>;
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
pub(crate) fn poll(timeout: Option<Duration>, filter: &impl Filter) -> Option<io::Result<bool>> {
    READER.with(|reader| {
        reader.borrow_mut().as_mut().map(|reader| {
            reader.poll(
                timeout,
                &|event| filter.eval(event),
                filter.eval(&InternalEvent::CursorPosition(0, 0)),
            )
        })
    })
}
pub(crate) fn read(filter: &impl Filter) -> Option<io::Result<Stamped>> {
    READER.with(|reader| {
        reader.borrow_mut().as_mut().map(|reader| {
            reader.read(
                &|event| filter.eval(event),
                filter.eval(&InternalEvent::CursorPosition(0, 0)),
            )
        })
    })
}
