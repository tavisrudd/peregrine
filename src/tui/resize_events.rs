//! Nonblocking resize-event coalescing. The event owner keeps input responsive;
//! window layout and rendering consume only the latest size from each ready batch.

use crossterm::event::{self, Event};
use std::{io, time::Duration};

const MAX_READY_EVENTS: usize = 256;

pub(super) struct ResizeBatch {
    pub width: u16,
    pub height: u16,
    pub deferred: Option<Event>,
}

pub(super) fn coalesce_ready_resizes(width: u16, height: u16) -> io::Result<ResizeBatch> {
    coalesce_with(width, height, || {
        if event::poll(Duration::ZERO)? {
            event::read().map(Some)
        } else {
            Ok(None)
        }
    })
}

fn coalesce_with(
    mut width: u16,
    mut height: u16,
    mut next_ready: impl FnMut() -> io::Result<Option<Event>>,
) -> io::Result<ResizeBatch> {
    let mut deferred = None;
    for _ in 0..MAX_READY_EVENTS {
        match next_ready()? {
            Some(Event::Resize(next_width, next_height)) => {
                width = next_width;
                height = next_height;
            }
            Some(other) if super::ignored_input(&other) => {}
            Some(other) => {
                deferred = Some(other);
                break;
            }
            None => break,
        }
    }
    Ok(ResizeBatch {
        width,
        height,
        deferred,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
    use std::collections::VecDeque;

    #[test]
    fn keeps_latest_ready_size_and_preserves_first_nonresize_input() {
        let key = Event::Key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
        let mut queued =
            VecDeque::from([Event::Resize(82, 24), Event::Resize(84, 26), key.clone()]);
        let batch = coalesce_with(80, 20, || Ok(queued.pop_front())).unwrap();
        assert_eq!((batch.width, batch.height), (84, 26));
        assert_eq!(batch.deferred, Some(key));
    }

    #[test]
    fn key_releases_between_resizes_do_not_end_the_batch() {
        let release = Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('q'),
            KeyModifiers::NONE,
            KeyEventKind::Release,
        ));
        let mut queued = VecDeque::from([release, Event::Resize(90, 30)]);
        let batch = coalesce_with(80, 20, || Ok(queued.pop_front())).unwrap();
        assert_eq!((batch.width, batch.height), (90, 30));
        assert!(batch.deferred.is_none());
    }

    #[test]
    fn bounded_drain_does_not_wait_for_future_events() {
        let mut queued = VecDeque::from(vec![Event::Resize(81, 21); MAX_READY_EVENTS + 1]);
        let batch = coalesce_with(80, 20, || Ok(queued.pop_front())).unwrap();
        assert_eq!((batch.width, batch.height), (81, 21));
        assert_eq!(queued.len(), 1);
        assert!(batch.deferred.is_none());
        let empty = coalesce_with(80, 20, || Ok(None)).unwrap();
        assert_eq!((empty.width, empty.height), (80, 20));
    }
}
