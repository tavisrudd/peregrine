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
mod tests;
