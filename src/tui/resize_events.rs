//! Resize events: nonblocking coalescing, so window layout and rendering
//! consume only the latest size from each ready batch, and the size checks
//! that turn a terminal size the loop missed into a resize event.

use super::{
    interaction_input::InputEvent, interaction_statistics::Outcome, interaction_timing::Tracker,
    ScreenSize,
};
use crossterm::event::Event;
use std::{
    io,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

const MAX_READY_EVENTS: usize = 256;

/// Set by every SIGWINCH, beside crossterm's own handler. crossterm 0.29
/// can drop a SIGWINCH: its epoll registration is edge-triggered, and when
/// terminal input and the signal become ready in the same poll it returns
/// the input without reading the signal pipe, which is then not reported
/// again until the next signal. tmux switching a window to another client
/// sends the resize together with that client's focus event or key, so the
/// loop asks the terminal for its size after any signal: with the next
/// input (`resize_on_size_change`), or before it waits for input when
/// nothing is ready (`missed_resize`). Registered before the first size
/// query, it also catches a resize before crossterm installs its handler.
pub(super) struct WinchFlag {
    raised: Arc<AtomicBool>,
    #[cfg(unix)]
    handler: Option<signal_hook::SigId>,
}

impl WinchFlag {
    pub(super) fn register() -> Self {
        let raised = Arc::new(AtomicBool::new(false));
        Self {
            // Without the handler, focus and C-l still check the size.
            #[cfg(unix)]
            handler: signal_hook::flag::register(
                signal_hook::consts::SIGWINCH,
                Arc::clone(&raised),
            )
            .ok(),
            raised,
        }
    }

    /// Whether a SIGWINCH arrived since the last `take`, clearing it.
    pub(super) fn take(&self) -> bool {
        self.raised.swap(false, Ordering::AcqRel)
    }

    fn raised(&self) -> bool {
        self.raised.load(Ordering::Acquire)
    }
}

/// Before the loop blocks waiting for input: a SIGWINCH arrived but
/// crossterm has no event ready (`ready`), so it dropped the signal and no
/// resize event will come. Returns the resize to handle when `size`
/// disagrees with `screen`. When an event is ready it is left to crossterm
/// (its own resize, or input that `resize_on_size_change` checks).
pub(super) fn missed_resize(
    winch: &WinchFlag,
    screen: ScreenSize,
    ready: impl FnOnce() -> io::Result<bool>,
    size: impl FnOnce() -> io::Result<(u16, u16)>,
) -> io::Result<Option<Event>> {
    if !winch.raised() || ready()? {
        return Ok(None);
    }
    winch.take();
    Ok(changed_size(screen, size).map(|(width, height)| Event::Resize(width, height)))
}

fn changed_size(
    screen: ScreenSize,
    size: impl FnOnce() -> io::Result<(u16, u16)>,
) -> Option<(u16, u16)> {
    size().ok().filter(|&(width, height)| {
        (width as usize, height as usize) != (screen.width, screen.height)
    })
}

impl Drop for WinchFlag {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Some(handler) = self.handler.take() {
            signal_hook::low_level::unregister(handler);
        }
    }
}

/// The terminal's size is the truth, never the loop's cached `screen`. When
/// `checks_size` (focus gained, the `C-l` repaint, or a SIGWINCH since the
/// last check) and `size` disagrees with `screen`, the returned input is a
/// resize event, which the loop handles like any other resize, and the
/// second value is the original input to replay afterwards (a key still
/// acts, at the new size; a focus event has nothing left to do).
pub(super) fn resize_on_size_change(
    input: Event,
    checks_size: bool,
    screen: ScreenSize,
    size: impl FnOnce() -> io::Result<(u16, u16)>,
) -> (Event, Option<Event>) {
    if !checks_size || matches!(input, Event::Resize(..)) {
        return (input, None);
    }
    match changed_size(screen, size) {
        Some((width, height)) => {
            let replay = (!matches!(input, Event::FocusGained)).then_some(input);
            (Event::Resize(width, height), replay)
        }
        None => (input, None),
    }
}

pub(super) struct ResizeBatch {
    pub width: u16,
    pub height: u16,
}

/// Drain only while the loop's replay slot is empty. A held input must run
/// before any later terminal input, including a resize still in the queue.
pub(super) fn coalesce_ready_resizes(
    width: u16,
    height: u16,
    deferred: &mut Option<InputEvent>,
    tracker: &mut Tracker,
) -> io::Result<ResizeBatch> {
    coalesce_observed_with(width, height, deferred, tracker, || {
        if super::key_input::poll(Duration::ZERO)? {
            super::key_input::read_observed().map(Some)
        } else {
            Ok(None)
        }
    })
}

fn coalesce_observed_with(
    mut width: u16,
    mut height: u16,
    deferred: &mut Option<InputEvent>,
    tracker: &mut Tracker,
    mut next_ready: impl FnMut() -> io::Result<Option<InputEvent>>,
) -> io::Result<ResizeBatch> {
    if deferred.is_some() {
        return Ok(ResizeBatch { width, height });
    }
    for _ in 0..MAX_READY_EVENTS {
        let Some(next) = next_ready()? else { break };
        tracker.observe(&next);
        match &next.event {
            Event::Resize(next_width, next_height) => {
                if crate::wake::is_wake(&next.event, width as usize, height as usize) {
                    tracker.forget_input(&next);
                    continue;
                }
                width = *next_width;
                height = *next_height;
                tracker.absorb(next, Instant::now());
            }
            other if super::ignored_input(other) => {
                tracker.discard(next, Outcome::NoChange, Instant::now())
            }
            _ => {
                *deferred = Some(next);
                break;
            }
        }
    }
    Ok(ResizeBatch { width, height })
}

/// Raw fixtures exercise the same drain implementation with explicit synthetic
/// provenance; production never strips stamps when queueing an unmatched input.
#[cfg(test)]
fn coalesce_with(
    width: u16,
    height: u16,
    deferred: &mut Option<Event>,
    tracker: &mut Tracker,
    mut next_ready: impl FnMut() -> io::Result<Option<Event>>,
) -> io::Result<ResizeBatch> {
    let mut observed = deferred.take().map(InputEvent::synthetic);
    let result = coalesce_observed_with(width, height, &mut observed, tracker, || {
        next_ready().map(|event| event.map(InputEvent::synthetic))
    });
    *deferred = observed.map(|observed| observed.event);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
    use std::collections::VecDeque;

    const SCREEN: ScreenSize = ScreenSize {
        width: 100,
        height: 30,
    };

    #[test]
    fn a_new_terminal_size_on_focus_or_after_a_signal_becomes_a_resize() {
        // Another tmux client took the window: focus reports the new size
        // as a resize, with nothing left to replay.
        let (input, replay) =
            resize_on_size_change(Event::FocusGained, true, SCREEN, || Ok((54, 20)));
        assert_eq!(input, Event::Resize(54, 20));
        assert_eq!(replay, None);
        // A key (C-l, or any key after a SIGWINCH crossterm dropped)
        // resizes first, then acts at the new size.
        let control_l = Event::Key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL));
        let (input, replay) =
            resize_on_size_change(control_l.clone(), true, SCREEN, || Ok((54, 20)));
        assert_eq!(input, Event::Resize(54, 20));
        assert_eq!(replay, Some(control_l.clone()));
        // An unchanged size or a failed query keeps the input.
        let (input, replay) =
            resize_on_size_change(Event::FocusGained, true, SCREEN, || Ok((100, 30)));
        assert_eq!((input, replay), (Event::FocusGained, None));
        let (input, replay) = resize_on_size_change(control_l.clone(), true, SCREEN, || {
            Err(io::Error::other("no tty"))
        });
        assert_eq!((input, replay), (control_l, None));
    }

    #[test]
    fn ordinary_input_and_resizes_never_query_the_terminal() {
        let key = Event::Key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
        let (input, replay) = resize_on_size_change(key.clone(), false, SCREEN, || {
            panic!("size queried for ordinary input")
        });
        assert_eq!((input, replay), (key, None));
        let (input, replay) = resize_on_size_change(Event::Resize(54, 20), true, SCREEN, || {
            panic!("size queried for a resize event")
        });
        assert_eq!((input, replay), (Event::Resize(54, 20), None));
    }

    #[test]
    fn a_sigwinch_raises_the_flag() {
        // Other tests' workers may wake the loop with SIGWINCH too, so this
        // asserts only that a raised signal is seen.
        let winch = WinchFlag::register();
        // SAFETY: raising a signal this process handles touches no memory.
        unsafe {
            libc::raise(libc::SIGWINCH);
        }
        assert!(winch.take());
    }

    fn raised_flag() -> WinchFlag {
        WinchFlag {
            raised: Arc::new(AtomicBool::new(true)),
            #[cfg(unix)]
            handler: None,
        }
    }

    #[test]
    fn a_signal_crossterm_dropped_becomes_a_resize_before_waiting() {
        // Nothing ready after a signal: crossterm dropped it.
        let winch = raised_flag();
        let resize = missed_resize(&winch, SCREEN, || Ok(false), || Ok((54, 20))).unwrap();
        assert_eq!(resize, Some(Event::Resize(54, 20)));
        assert!(!winch.take());
        // A ready event is left to crossterm and the flag to the next input.
        let winch = raised_flag();
        let resize = missed_resize(&winch, SCREEN, || Ok(true), || panic!("size queried")).unwrap();
        assert_eq!(resize, None);
        assert!(winch.take());
        // No signal: no query. Same size: nothing to do.
        let resize = missed_resize(
            &winch,
            SCREEN,
            || panic!("polled"),
            || panic!("size queried"),
        );
        assert_eq!(resize.unwrap(), None);
        let winch = raised_flag();
        let resize = missed_resize(&winch, SCREEN, || Ok(false), || Ok((100, 30))).unwrap();
        assert_eq!(resize, None);
    }

    #[test]
    fn observed_resize_drain_accounts_for_followers_and_retains_unmatched_ingress() {
        use super::super::interaction_input::Stamp;
        let started = Instant::now();
        let observed = |id, event| {
            let kind = match event {
                Event::Resize(..) => super::super::interaction_statistics::Kind::Resize,
                _ => super::super::interaction_statistics::Kind::Key,
            };
            InputEvent::with_stamp(event, Some(Stamp { id, kind, started }))
        };
        let mut tracker = Tracker::default();
        tracker.enter(observed(1, Event::Resize(80, 20)), started);
        let mut queued = VecDeque::from([
            observed(2, Event::Resize(82, 24)),
            observed(3, Event::Resize(84, 26)),
            observed(
                4,
                Event::Key(KeyEvent::new_with_kind(
                    KeyCode::Null,
                    KeyModifiers::NONE,
                    KeyEventKind::Release,
                )),
            ),
            observed(
                5,
                Event::Key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE)),
            ),
        ]);
        let mut deferred = None;
        let batch = coalesce_observed_with(80, 20, &mut deferred, &mut tracker, || {
            Ok(queued.pop_front())
        })
        .unwrap();
        assert_eq!((batch.width, batch.height), (84, 26));
        let retained = deferred.take().unwrap();
        assert_eq!(
            retained.stamp.unwrap(),
            Stamp {
                id: 5,
                kind: super::super::interaction_statistics::Kind::Key,
                started
            }
        );
        assert_eq!(tracker.statistics.snapshot(80).version, 3);
        tracker.complete(Instant::now(), true, false);
        assert_eq!(tracker.statistics.snapshot(80).version, 4);
    }

    #[test]
    fn keeps_latest_ready_size_and_preserves_first_nonresize_input() {
        let mut tracker = Tracker::default();
        let key = Event::Key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
        let mut queued =
            VecDeque::from([Event::Resize(82, 24), Event::Resize(84, 26), key.clone()]);
        let mut deferred = None;
        let batch = coalesce_with(80, 20, &mut deferred, &mut tracker, || {
            Ok(queued.pop_front())
        })
        .unwrap();
        assert_eq!((batch.width, batch.height), (84, 26));
        assert_eq!(deferred, Some(key));
    }

    #[test]
    fn resize_replay_runs_before_later_terminal_events() {
        let mut tracker = Tracker::default();
        let held = Event::Key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
        let later = Event::Key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE));
        let last = Event::Key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
        let (resize, mut deferred) =
            resize_on_size_change(held.clone(), true, SCREEN, || Ok((54, 20)));
        assert_eq!(resize, Event::Resize(54, 20));
        let mut queued = VecDeque::from([Event::Resize(82, 24), later.clone(), last.clone()]);
        let batch = coalesce_with(54, 20, &mut deferred, &mut tracker, || {
            panic!("polled ahead of replay")
        })
        .unwrap();
        assert_eq!((batch.width, batch.height), (54, 20));
        assert_eq!(deferred.take(), Some(held));
        let batch = coalesce_with(54, 20, &mut deferred, &mut tracker, || {
            Ok(queued.pop_front())
        })
        .unwrap();
        assert_eq!((batch.width, batch.height), (82, 24));
        assert_eq!(deferred.take(), Some(later));
        assert_eq!(queued.pop_front(), Some(last));
        assert!(queued.is_empty());
    }

    #[test]
    fn resize_replay_guard_and_ready_drain_do_not_allocate() {
        let mut tracker = Tracker::default();
        let key = Event::Key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
        let mut deferred = Some(key.clone());
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                coalesce_with(54, 20, &mut deferred, &mut tracker, || {
                    panic!("polled ahead of replay")
                })
                .unwrap();
                deferred.take();
                let mut queued = [Event::Resize(100, 30), key.clone()].into_iter();
                coalesce_with(54, 20, &mut deferred, &mut tracker, || Ok(queued.next())).unwrap();
            }
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    fn key_releases_between_resizes_do_not_end_the_batch() {
        let mut tracker = Tracker::default();
        let release = Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('q'),
            KeyModifiers::NONE,
            KeyEventKind::Release,
        ));
        let mut queued = VecDeque::from([release, Event::Resize(90, 30)]);
        let mut deferred = None;
        let batch = coalesce_with(80, 20, &mut deferred, &mut tracker, || {
            Ok(queued.pop_front())
        })
        .unwrap();
        assert_eq!((batch.width, batch.height), (90, 30));
        assert!(deferred.is_none());
    }

    #[test]
    fn bounded_drain_does_not_wait_for_future_events() {
        let mut tracker = Tracker::default();
        let mut queued = VecDeque::from(vec![Event::Resize(81, 21); MAX_READY_EVENTS + 1]);
        let mut deferred = None;
        let batch = coalesce_with(80, 20, &mut deferred, &mut tracker, || {
            Ok(queued.pop_front())
        })
        .unwrap();
        assert_eq!((batch.width, batch.height), (81, 21));
        assert_eq!(queued.len(), 1);
        assert!(deferred.is_none());
        let empty = coalesce_with(80, 20, &mut deferred, &mut tracker, || Ok(None)).unwrap();
        assert_eq!((empty.width, empty.height), (80, 20));
    }
}
