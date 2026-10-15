//! Input payload and move-only observation provenance. Telemetry retains Stamp,
//! never key text, paste contents, pointer coordinates or other payload data.
use super::interaction_statistics::Kind;
use crossterm::event::Event;
use std::time::Instant;

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Stamp {
    pub id: u64,
    pub kind: Kind,
    pub started: Instant,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct InputEvent {
    pub event: Event,
    pub stamp: Option<Stamp>,
}

impl InputEvent {
    pub(super) fn synthetic(event: Event) -> Self {
        Self { event, stamp: None }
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
        }
    }
    pub(super) fn with_stamp(event: Event, stamp: Option<Stamp>) -> Self {
        Self { event, stamp }
    }
    pub(super) fn into_parts(self) -> (Event, Option<Stamp>) {
        (self.event, self.stamp)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn payload_replacement_moves_the_original_stamp_without_minting_a_sample() {
        let started = Instant::now();
        let original = InputEvent::with_stamp(
            Event::Resize(100, 30),
            Some(Stamp {
                id: 7,
                kind: Kind::Resize,
                started,
            }),
        );
        let (_, stamp) = original.into_parts();
        let resized = InputEvent::with_stamp(Event::Resize(54, 24), stamp);
        assert_eq!(
            resized.stamp.unwrap(),
            Stamp {
                id: 7,
                kind: Kind::Resize,
                started
            }
        );
        assert!(InputEvent::synthetic(Event::Resize(54, 24)).stamp.is_none());
    }
}
