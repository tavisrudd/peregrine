//! The window's input pace: one tracker of the motions that reach the
//! window (key, mouse and resize input, and the scroll steps they make),
//! each with its kind, direction and time. Everything that asks "is input
//! arriving fast" asks this tracker with its own threshold: frame pacing's
//! burst start, resize coalescing, the page and wheel ramps (and the
//! wheel's tail), the header's fast-scroll hold, and the 30 frames a
//! second of a fast run in a picker that previews.

use std::time::{Duration, Instant};

/// Scroll motions closer together than this (more than 30 a second: a
/// fast key repeat or a wheel) make a fast run, which stays fast until this
/// long after its latest motion.
pub(super) const FAST_RUN_GAP: Duration = Duration::from_micros(33_334);

/// The frame interval during a fast run in a picker that previews: 30
/// frames a second, so fewer previews are published and drawn while the
/// selection races past them (window plan, `decision-fast-scroll-rate`).
pub(super) const FAST_RUN_FRAME: Duration = Duration::from_micros(33_334);

/// What one input does, as far as its pace is concerned.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Motion {
    /// An arrow key: one line in a direction.
    Line(isize),
    /// A page key.
    Page(isize),
    /// A wheel tick.
    Wheel(isize),
    Resize,
    /// Any other input: it scrolls nothing and ends every run.
    Other,
}

impl Motion {
    fn same_kind(self, other: Self) -> bool {
        std::mem::discriminant(&self) == std::mem::discriminant(&other)
    }

    fn scrolls(self) -> bool {
        matches!(self, Self::Line(_) | Self::Page(_) | Self::Wheel(_))
    }
}

/// One ramp step: a motion the page or wheel ramp turned into a scroll.
#[derive(Clone, Copy, Debug)]
struct Step {
    motion: Motion,
    at: Instant,
}

#[derive(Debug, Default)]
pub(super) struct InputPace {
    /// The latest key, mouse or resize input.
    last_input: Option<Instant>,
    /// The latest resize.
    last_resize: Option<Instant>,
    /// The latest ramp step of the current run: inputs of one kind with no
    /// input of another kind between them.
    run: Option<Step>,
    /// The latest two scroll motions (lines, pages, wheel ticks, the
    /// wheel's tail): whether the window is scrolling fast.
    scroll: Option<Instant>,
    scroll_before: Option<Instant>,
}

impl InputPace {
    /// Records a key, mouse or resize input at `now`, and returns whether it
    /// starts a burst: no input arrived during the `quiet` before it.
    pub(super) fn input(&mut self, now: Instant, quiet: Duration) -> bool {
        let starts = self
            .last_input
            .is_none_or(|last| now.saturating_duration_since(last) >= quiet);
        self.last_input = Some(now);
        starts
    }

    /// Records a resize at `now`, and returns whether it follows the
    /// previous resize by less than `within`.
    pub(super) fn resize(&mut self, now: Instant, within: Duration) -> bool {
        let fast = self
            .last_resize
            .is_some_and(|previous| now.saturating_duration_since(previous) < within);
        self.last_resize = Some(now);
        fast
    }

    /// Records what an input does. An input of another kind than the
    /// current run's ends that run; a line, page or wheel input is a scroll
    /// motion.
    pub(super) fn motion(&mut self, motion: Motion, now: Instant) {
        if self.run.is_some_and(|step| !step.motion.same_kind(motion)) {
            self.run = None;
        }
        if motion.scrolls() {
            self.scrolled(now);
        }
    }

    /// Records a ramp step of `count` coalesced inputs, and returns the
    /// time per input since the run's previous step, or `None` when this
    /// step starts a run (the first of its kind, or a change of direction).
    pub(super) fn step(&mut self, motion: Motion, count: usize, now: Instant) -> Option<Duration> {
        let gap = self
            .run
            .filter(|step| step.motion == motion)
            .map(|step| now.saturating_duration_since(step.at) / count.max(1) as u32);
        self.run = Some(Step { motion, at: now });
        gap
    }

    /// Whether the current run is of `motion`'s kind: no input of another
    /// kind came since its latest step.
    pub(super) fn in_run(&self, motion: Motion) -> bool {
        self.run.is_some_and(|step| step.motion.same_kind(motion))
    }

    /// Records a scroll motion that no input of its own announced: the
    /// wheel's tail, or inputs coalesced into one burst.
    pub(super) fn scrolled(&mut self, now: Instant) {
        self.scroll_before = self.scroll;
        self.scroll = Some(now);
    }

    /// Until when the window is scrolling fast, if it is: its latest two
    /// scroll motions came within `gap` of each other, and it stays fast
    /// until `gap` after the latest.
    pub(super) fn fast_until(&self, gap: Duration) -> Option<Instant> {
        let (before, last) = (self.scroll_before?, self.scroll?);
        (last.saturating_duration_since(before) <= gap).then_some(last + gap)
    }

    /// Whether a fast run is in progress at `now` (`FAST_RUN_GAP`).
    pub(super) fn in_fast_run(&self, now: Instant) -> bool {
        self.fast_until(FAST_RUN_GAP)
            .is_some_and(|until| now < until)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(start: Instant, millis: u64) -> Instant {
        start + Duration::from_millis(millis)
    }

    #[test]
    fn a_fast_run_needs_close_motions_and_ends_a_gap_after_the_last() {
        let start = Instant::now();
        let mut pace = InputPace::default();
        pace.motion(Motion::Line(1), start);
        assert!(!pace.in_fast_run(start), "one motion is no run");
        pace.motion(Motion::Line(1), at(start, 40));
        assert!(!pace.in_fast_run(at(start, 40)), "25 a second is not fast");
        pace.motion(Motion::Wheel(1), at(start, 51));
        assert!(pace.in_fast_run(at(start, 51)));
        assert!(pace.in_fast_run(at(start, 84)));
        assert!(!pace.in_fast_run(at(start, 85)), "the run ended");
    }

    #[test]
    fn input_starts_a_burst_only_after_a_quiet_interval() {
        let start = Instant::now();
        let quiet = Duration::from_millis(16);
        let mut pace = InputPace::default();
        assert!(pace.input(start, quiet));
        assert!(!pace.input(at(start, 15), quiet));
        assert!(pace.input(at(start, 31), quiet));
    }

    #[test]
    fn resizes_are_fast_only_inside_the_threshold() {
        let start = Instant::now();
        let within = Duration::from_millis(60);
        let mut pace = InputPace::default();
        assert!(!pace.resize(start, within));
        assert!(pace.resize(at(start, 59), within));
        assert!(!pace.resize(at(start, 119), within));
    }

    #[test]
    fn steps_measure_one_run_of_one_kind_and_direction() {
        let start = Instant::now();
        let mut pace = InputPace::default();
        assert_eq!(pace.step(Motion::Page(1), 1, start), None);
        assert_eq!(
            pace.step(Motion::Page(1), 2, at(start, 80)),
            Some(Duration::from_millis(40))
        );
        // A change of direction starts a new run.
        assert_eq!(pace.step(Motion::Page(-1), 1, at(start, 90)), None);
        // An input of the same kind keeps the run; another kind ends it.
        pace.motion(Motion::Page(-1), start);
        assert!(pace.in_run(Motion::Page(0)));
        pace.motion(Motion::Other, start);
        assert!(!pace.in_run(Motion::Page(0)));
        assert_eq!(pace.step(Motion::Page(-1), 1, at(start, 100)), None);
        // A wheel input ends a page run.
        pace.motion(Motion::Wheel(1), start);
        assert_eq!(pace.step(Motion::Page(-1), 1, at(start, 102)), None);
    }

    #[test]
    fn only_scroll_motions_inside_the_gap_are_fast() {
        let start = Instant::now();
        let gap = Duration::from_millis(100);
        let mut pace = InputPace::default();
        pace.motion(Motion::Line(1), start);
        assert_eq!(pace.fast_until(gap), None, "one press is not fast");
        pace.motion(Motion::Line(1), at(start, 101));
        assert_eq!(pace.fast_until(gap), None, "presses a gap apart");
        pace.motion(Motion::Other, at(start, 110));
        pace.motion(Motion::Resize, at(start, 120));
        assert_eq!(pace.fast_until(gap), None, "only scrolling counts");
        pace.motion(Motion::Wheel(1), at(start, 130));
        assert_eq!(pace.fast_until(gap), Some(at(start, 230)));
        pace.scrolled(at(start, 200));
        assert_eq!(pace.fast_until(gap), Some(at(start, 300)));
    }
}
