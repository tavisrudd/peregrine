//! Wake the idle event loop from another thread.
//!
//! crossterm gives other threads no way to interrupt `event::poll` or
//! `event::read`, which watch only the terminal and SIGWINCH. A wake
//! therefore records the request and raises SIGWINCH on this process:
//! crossterm answers with a resize event at the unchanged terminal size,
//! which [`is_wake`] recognizes, so the loop runs one pass (draining
//! background notices) without repainting the screen as a resize would.

use crossterm::event::Event;
use std::sync::atomic::{AtomicBool, Ordering};

static REQUESTED: AtomicBool = AtomicBool::new(false);

/// Ask the event loop to run one pass soon, even while it waits for input.
pub(super) fn request() {
    REQUESTED.store(true, Ordering::Release);
    #[cfg(unix)]
    // SAFETY: `kill` on this process's own id with a standard signal touches
    // no memory; SIGWINCH is either handled by crossterm's signal hook or,
    // before the terminal is set up, ignored by default.
    unsafe {
        libc::kill(libc::getpid(), libc::SIGWINCH);
    }
}

/// Whether `input` is the resize a wake produced: a wake is pending and the
/// terminal size has not changed. A real resize to a new size is never
/// taken for a wake. Every resize clears the request, so a wake that
/// crossterm merged into a real resize cannot swallow a later one.
pub(super) fn is_wake(input: &Event, width: usize, height: usize) -> bool {
    take_wake(&REQUESTED, input, width, height)
}

/// Forget a pending wake whose resize a burst of resize events absorbed:
/// the loop runs its pass for that burst anyway.
pub(super) fn clear() {
    REQUESTED.store(false, Ordering::Release);
}

fn take_wake(requested: &AtomicBool, input: &Event, width: usize, height: usize) -> bool {
    let Event::Resize(w, h) = input else {
        return false;
    };
    requested.swap(false, Ordering::AcqRel) && (*w as usize, *h as usize) == (width, height)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_same_size_resize_after_a_request_is_a_wake() {
        let requested = AtomicBool::new(false);
        assert!(!take_wake(&requested, &Event::Resize(80, 24), 80, 24));
        requested.store(true, Ordering::Release);
        assert!(!take_wake(&requested, &Event::FocusGained, 80, 24));
        // A real resize that carried the wake clears it: the next resize at
        // the same size is a real one again.
        assert!(!take_wake(&requested, &Event::Resize(100, 24), 80, 24));
        assert!(!take_wake(&requested, &Event::Resize(80, 24), 80, 24));
        requested.store(true, Ordering::Release);
        assert!(take_wake(&requested, &Event::Resize(80, 24), 80, 24));
        // One request wakes the loop once.
        assert!(!take_wake(&requested, &Event::Resize(80, 24), 80, 24));
    }
}
