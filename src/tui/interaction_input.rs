//! Input payload and move-only observation provenance. Telemetry retains decoded
//! keys, mouse gestures/positions and bounded binding sequences, but no paste contents.
use super::interaction_statistics::Kind;
use crossterm::event::Event;
use std::time::Instant;

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Stamp {
    pub id: u64,
    pub kind: Kind,
    pub started: Instant,
}

/// One move-only cursor-publication admission. Only observed terminal input
/// and explicit controller ingress issue it; retaining/replaying text does not.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct CursorPublication(());
impl CursorPublication {
    pub(super) fn controller() -> Self {
        Self(())
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct InputEvent {
    pub event: Event,
    pub stamp: Option<Stamp>,
    cursor_publication: Option<CursorPublication>,
    /// When a lone Esc's wait for the rest of an Alt key ended; its event
    /// starts with that wait as its own phase rather than as queueing.
    pub escape_wait: Option<Instant>,
    pub wait: Option<crate::event_trace::InputWait>,
}

impl InputEvent {
    pub(super) fn synthetic(event: Event) -> Self {
        Self {
            event,
            stamp: None,
            cursor_publication: None,
            escape_wait: None,
            wait: None,
        }
    }
    /// A genuinely observed cause gets one process-wide identity at ingress.
    pub(super) fn observed(event: Event, kind: Kind, started: Instant) -> Self {
        Self {
            event,
            stamp: Some(Stamp {
                id: crate::event_trace::new_event_id().0,
                kind,
                started,
            }),
            cursor_publication: Some(CursorPublication(())),
            escape_wait: None,
            wait: None,
        }
    }
    pub(super) fn with_stamp(event: Event, stamp: Option<Stamp>) -> Self {
        Self {
            event,
            stamp,
            cursor_publication: None,
            escape_wait: None,
            wait: None,
        }
    }
    /// Put back an existing ingress permit when an unexecuted event is queued.
    /// This transfers authority; it never creates another permit.
    pub(super) fn restore_cursor_publication(&mut self, permit: CursorPublication) {
        self.cursor_publication = Some(permit);
    }
    pub(super) fn take_cursor_publication(&mut self) -> Option<CursorPublication> {
        self.cursor_publication.take()
    }
    pub(super) fn after_escape_wait(mut self, until: Instant) -> Self {
        self.escape_wait = Some(until);
        self
    }
    pub(super) fn into_parts(self) -> (Event, Option<Stamp>) {
        (self.event, self.stamp)
    }
}

#[cfg(test)]
mod tests;
