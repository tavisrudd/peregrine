//! Frame timing against the performance.org budgets. The event loop marks
//! each frame's phases, from the input (or wake) that started it to the end
//! of the terminal write. A frame within budget costs only the clock reads:
//! the marks are plain `Instant`s and nothing is allocated or formatted. A
//! frame over budget becomes a [`FrameReport`] for `*log*`, without an echo.

use crate::org_node::{duration_label, OrgBlock, OrgNode, OrgPath, ToOrgNode};
use crossterm::event::{Event, KeyEvent, MouseEventKind};
use serde::Serialize;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// The interactive frame budget (performance.org, frame invariant 1).
pub(super) const FRAME_BUDGET: Duration = Duration::from_millis(8);
/// Launch to first paint (performance.org, frame invariant 7).
pub(super) const STARTUP_BUDGET: Duration = Duration::from_millis(16);

/// When the process started, for the startup budget. Set first thing in
/// `main`; a test build without it measures from the first frame's start.
pub(crate) static LAUNCHED: OnceLock<Instant> = OnceLock::new();

/// What started a frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Trigger {
    Startup,
    Key(KeyEvent),
    Mouse(MouseEventKind),
    Resize(u16, u16),
    /// No input: a timer, a worker result or a background notice.
    Wake,
}

impl Trigger {
    /// The trigger for an input event; focus, paste and wake events count
    /// as a wake.
    pub(super) fn of(event: &Event) -> Self {
        match event {
            Event::Key(key) => Self::Key(*key),
            Event::Mouse(mouse) => Self::Mouse(mouse.kind),
            Event::Resize(width, height) => Self::Resize(*width, *height),
            _ => Self::Wake,
        }
    }

    pub(super) fn label(self) -> String {
        match self {
            Self::Startup => "startup".to_owned(),
            Self::Key(key) => format!("key {}", super::keymap::key_label(key)),
            Self::Mouse(kind) => format!("mouse {kind:?}").to_ascii_lowercase(),
            Self::Resize(width, height) => format!("resize to {width}x{height}"),
            Self::Wake => "wake".to_owned(),
        }
    }
}

/// The phase marks of the frame in progress. Every field is `Copy`.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct FrameTimer {
    started: Option<(Instant, Trigger)>,
    /// The loop came back from handling the input.
    handled: Option<Instant>,
    /// Time spent waiting for the frame pacing deadline, not counted.
    paced: Duration,
    /// When the frame was first held for code highlighting.
    held_since: Option<Instant>,
    held: Duration,
    canvas_started: Option<Instant>,
    /// The frame refreshed a shown `*log*`.
    log_refresh: bool,
    pub(super) wait: Option<crate::event_trace::InputWait>,
}

/// How long each phase of a presented frame took.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
pub(super) struct Phases {
    /// Input handling, with any reflow or render it did.
    pub(super) input: Duration,
    /// The loop's other work before drawing: worker results, resize fit,
    /// notices.
    pub(super) update: Duration,
    /// Held for code highlighting (performance.org, frame invariant 2).
    pub(super) code_hold: Duration,
    /// Drawing the canvas.
    pub(super) canvas: Duration,
    /// Diffing and writing to the terminal.
    pub(super) present: Duration,
    /// Waiting for the frame pacing deadline; not counted against the
    /// budget.
    pub(super) paced: Duration,
}

impl FrameTimer {
    /// A timer whose first frame is measured from launch.
    pub(super) fn at_launch(now: Instant) -> Self {
        Self {
            started: Some((*LAUNCHED.get().unwrap_or(&now), Trigger::Startup)),
            ..Self::default()
        }
    }

    /// An input or wake event arrived; the first one since the last
    /// present starts the frame.
    pub(super) fn input(&mut self, now: Instant, trigger: Trigger) {
        if self.started.is_none() {
            self.started = Some((now, trigger));
        }
    }

    pub(super) fn input_with_wait(
        &mut self,
        now: Instant,
        trigger: Trigger,
        wait: Option<crate::event_trace::InputWait>,
    ) {
        if self.started.is_none() {
            self.wait = wait;
        }
        self.input(now, trigger);
    }

    /// A loop pass begins; the first after the frame started ends its
    /// input handling.
    pub(super) fn pass(&mut self, now: Instant) {
        if self.started.is_some() && self.handled.is_none() {
            self.handled = Some(now);
        }
    }

    /// The pass is about to draw; a frame with no input behind it is a
    /// wake that started with the pass.
    pub(super) fn drawing(&mut self, pass_start: Instant) {
        if self.started.is_none() {
            self.started = Some((pass_start, Trigger::Wake));
            self.handled = Some(pass_start);
        }
    }

    pub(super) fn add_paced(&mut self, waited: Duration) {
        self.paced += waited;
    }

    /// The frame is held for code highlighting.
    pub(super) fn hold(&mut self, now: Instant) {
        self.held_since.get_or_insert(now);
    }

    pub(super) fn log_refreshed(&mut self) {
        self.log_refresh = true;
    }

    pub(super) fn canvas(&mut self, now: Instant) {
        if let Some(since) = self.held_since.take() {
            self.held += now.saturating_duration_since(since);
        }
        self.canvas_started = Some(now);
    }

    /// The frame was written at `presented`, after the write started at
    /// `writing`. Returns the frame's timing when it went over its budget,
    /// and resets for the next frame either way. A wake that only
    /// refreshed `*log*` is not reported: it is the log showing an earlier
    /// report, and reporting it could feed itself.
    pub(super) fn presented(
        &mut self,
        writing: Instant,
        presented: Instant,
    ) -> Option<(Trigger, Duration, Duration, Phases)> {
        let timer = std::mem::take(self);
        let (start, trigger) = timer.started?;
        let budget = if trigger == Trigger::Startup {
            STARTUP_BUDGET
        } else {
            FRAME_BUDGET
        };
        let total = presented
            .saturating_duration_since(start)
            .saturating_sub(timer.paced);
        if total <= budget || (trigger == Trigger::Wake && timer.log_refresh) {
            return None;
        }
        let handled = timer.handled.unwrap_or(start);
        let canvas = timer.canvas_started.unwrap_or(writing);
        let phases = Phases {
            input: handled.saturating_duration_since(start),
            update: canvas
                .saturating_duration_since(handled)
                .saturating_sub(timer.paced)
                .saturating_sub(timer.held),
            code_hold: timer.held,
            canvas: writing.saturating_duration_since(canvas),
            present: presented.saturating_duration_since(writing),
            paced: timer.paced,
        };
        Some((trigger, budget, total, phases))
    }
}

/// Where the frame was drawn, gathered only for a frame over budget.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub(super) struct FrameContext {
    pub(super) view: String,
    pub(super) file: OrgPath,
    pub(super) window: String,
    pub(super) rows_written: usize,
    pub(super) bytes_written: usize,
    pub(super) held: Option<&'static str>,
}

impl ToOrgNode for FrameContext {}

/// A frame (or the startup) over its budget.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct FrameReport {
    pub(super) trigger: Trigger,
    pub(super) budget: Duration,
    pub(super) total: Duration,
    pub(super) phases: Phases,
    pub(super) context: FrameContext,
    pub(super) wait: Option<crate::event_trace::InputWait>,
    pub(super) work: Option<crate::event_trace::ProcessingBits>,
}

impl FrameReport {
    /// The entry's summary: time, trigger, view and file.
    pub(super) fn summary(&self) -> String {
        let file = self
            .context
            .file
            .path
            .file_name()
            .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
        if self.trigger == Trigger::Startup {
            return format!(
                "{} over {}: startup to the first frame of {file}",
                duration_label(self.total),
                duration_label(self.budget),
            );
        }
        format!(
            "{} over {}: {} in {} {file}",
            duration_label(self.total),
            duration_label(self.budget),
            self.trigger.label(),
            self.context.view,
        )
    }

    /// The heading's body: the phase table, then the context through the
    /// serde fallback (the file is a link to the line on screen).
    pub(super) fn fill(&self, node: &mut OrgNode) {
        let phases = [
            (
                if self.trigger == Trigger::Startup {
                    "launch to event loop"
                } else {
                    "input"
                },
                self.phases.input,
            ),
            ("update", self.phases.update),
            ("code hold", self.phases.code_hold),
            ("canvas", self.phases.canvas),
            ("present", self.phases.present),
            ("paced (not counted)", self.phases.paced),
        ];
        let mut rows = vec![vec!["phase".into(), "time".into()]];
        rows.extend(
            phases
                .iter()
                .filter(|(_, time)| !time.is_zero())
                .map(|(name, time)| vec![(*name).into(), duration_label(*time).into()]),
        );
        if let Some(wait) = &self.wait {
            rows.extend(super::interaction_wait::rows(wait, self.work));
        }
        node.body.push(OrgBlock::Table(rows));
        let mut context = self.context.to_org_node();
        context.title = "Context".into();
        node.children.push(context);
    }
}

/// The path shown in a frame report.
pub(super) fn report_path(path: PathBuf, line: Option<usize>) -> OrgPath {
    OrgPath { path, line }
}

#[cfg(test)]
mod tests {
    use super::{FrameTimer, Trigger, FRAME_BUDGET};
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use std::time::{Duration, Instant};

    #[test]
    fn a_frame_over_budget_reports_its_phases_and_pacing_is_not_counted() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let key = Trigger::Key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
        let mut timer = FrameTimer::default();
        timer.input(start, key);
        timer.input(at(1), Trigger::Wake);
        timer.pass(at(2));
        timer.add_paced(Duration::from_millis(30));
        timer.hold(at(33));
        timer.canvas(at(38));
        let (trigger, budget, total, phases) = timer.presented(at(40), at(41)).unwrap();
        assert_eq!((trigger, budget), (key, FRAME_BUDGET));
        assert_eq!(total, Duration::from_millis(11));
        assert_eq!(phases.input, Duration::from_millis(2));
        assert_eq!(phases.update, Duration::from_millis(1));
        assert_eq!(phases.code_hold, Duration::from_millis(5));
        assert_eq!(phases.canvas, Duration::from_millis(2));
        assert_eq!(phases.present, Duration::from_millis(1));
        // The timer resets: the next frame starts fresh and fits.
        timer.input(at(50), key);
        timer.pass(at(51));
        timer.canvas(at(52));
        assert!(timer.presented(at(53), at(54)).is_none());
        // Paced time alone does not make a frame slow.
        timer.input(at(60), key);
        timer.add_paced(Duration::from_millis(30));
        timer.canvas(at(91));
        assert!(timer.presented(at(92), at(93)).is_none());
    }

    #[test]
    fn a_wake_that_only_refreshed_the_log_is_not_reported() {
        let start = Instant::now();
        let mut timer = FrameTimer::default();
        timer.drawing(start);
        timer.log_refreshed();
        timer.canvas(start + Duration::from_millis(20));
        assert!(timer
            .presented(
                start + Duration::from_millis(21),
                start + Duration::from_millis(22)
            )
            .is_none());
        let mut timer = FrameTimer::default();
        timer.drawing(start);
        timer.canvas(start + Duration::from_millis(20));
        assert!(timer
            .presented(
                start + Duration::from_millis(21),
                start + Duration::from_millis(22)
            )
            .is_some());
    }
}
