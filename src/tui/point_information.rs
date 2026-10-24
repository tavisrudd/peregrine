//! Cancellable, frame-owned type information for the selected window's point.
use super::{buffer_store::RuntimeId, navigation::Navigation, window::WindowRef};
use crate::{mode::MajorMode, position::LiteralPosition, worker::WorkerJob};
use std::{
    path::Path,
    time::{Duration, Instant},
};

const IDLE_DELAY: Duration = Duration::from_millis(500);
const EMPTY_RETRY: Duration = Duration::from_secs(10);

/// A mode view supplies source facts; the frame owns scheduling and publication.
pub(super) struct Source<'a> {
    pub mode: &'static MajorMode,
    pub path: &'a Path,
    pub position: &'a LiteralPosition,
}

pub(super) trait PointInformation {
    fn point_information(&self) -> Option<Source<'_>> {
        None
    }
}

pub(super) struct Target<'a> {
    window: WindowRef,
    runtime: RuntimeId,
    source: Source<'a>,
}

pub(super) fn target(navigation: &Navigation) -> Option<Target<'_>> {
    let source = navigation.window().point_information()?;
    let runtime = navigation.displayed_identity.as_ref()?.runtime()?;
    let (resource, _) = navigation.resource_snapshot()?;
    source.position.belongs_to(&resource).then_some(Target {
        window: navigation.selected_window_ref(),
        runtime,
        source,
    })
}

struct Capture {
    window: WindowRef,
    runtime: RuntimeId,
    position: LiteralPosition,
}

impl Capture {
    fn matches(&self, target: &Target<'_>) -> bool {
        self.window == target.window
            && self.runtime == target.runtime
            && self.position == *target.source.position
    }
}

#[derive(Default)]
pub(super) struct Controller {
    capture: Option<Capture>,
    due: Option<Instant>,
    job: Option<WorkerJob<Option<Value>>>,
    value: Option<Value>,
}

#[derive(Debug, PartialEq)]
struct Value {
    plain: String,
    styled: Option<String>,
    generation: u64,
}

impl Controller {
    /// A wait predicate borrows publication readiness without adopting it.
    pub(super) fn result_ready(&self) -> bool {
        self.job.as_ref().is_some_and(WorkerJob::result_ready)
    }

    pub(super) fn due(&self) -> Option<Instant> {
        self.due
    }

    /// Reconcile cheap source identities before collecting or starting work.
    pub(super) fn poll(&mut self, target: Option<Target<'_>>, now: Instant) -> bool {
        let same = match (&self.capture, &target) {
            (Some(capture), Some(target)) => capture.matches(target),
            (None, None) => true,
            _ => false,
        };
        let mut changed = false;
        if !same {
            self.job = None;
            changed = self.value.take().is_some();
            self.capture = target.as_ref().map(|target| Capture {
                window: target.window,
                runtime: target.runtime,
                position: target.source.position.clone(),
            });
            self.due = target.as_ref().map(|_| now + IDLE_DELAY);
        }
        if let Some(result) = self.job.as_ref().and_then(WorkerJob::poll) {
            crate::event_trace::record_work(
                crate::event_trace::WorkKind::Collected,
                crate::wake::WORKER_RESULTS,
            );
            self.job = None;
            self.value = result.ok().flatten();
            self.due = self.value.is_none().then_some(now + EMPTY_RETRY);
            changed = true;
        }
        let generation = super::faces::generation();
        if let Some(value) = &mut self.value {
            if value.generation != generation {
                // A completed hover still provides current plain text. Only
                // its colors (or an in-flight style-only job) are obsolete.
                self.job = None;
                value.generation = generation;
                changed |= value.styled.take().is_some();
                self.due = Some(now);
            }
        }
        if self.due.is_some_and(|due| due <= now) {
            self.due = None;
            if let Some(target) = target {
                let mode = target.source.mode;
                let path = target.source.path.to_owned();
                let position = target.source.position.clone();
                let cached = self.value.as_ref().map(|value| value.plain.clone());
                let syntax = super::faces::settings().syntax_theme;
                self.job = Some(WorkerJob::spawn_waking(
                    "Point type information",
                    move |permit| {
                        let plain = match cached {
                            Some(plain) => Some(plain),
                            None => {
                                let root =
                                    crate::document::project_root_with_permit(&path, permit)?
                                        .unwrap_or_else(|| {
                                            path.parent().unwrap_or(Path::new(".")).to_owned()
                                        });
                                crate::xref::lsp::hover(
                                    mode,
                                    &root,
                                    &path,
                                    &position.resource().bytes,
                                    position.byte(),
                                    permit,
                                )?
                            }
                        };
                        Ok(plain.map(|plain| Value {
                            styled: super::highlight_excerpt(&plain, &path, syntax, permit),
                            plain,
                            generation,
                        }))
                    },
                ));
            }
        }
        changed
    }

    /// Drawing validates again: input may have moved point after early polling.
    pub(super) fn echo(&self, target: Option<Target<'_>>) -> Option<super::frame_echo::Text<'_>> {
        let target = target?;
        self.capture
            .as_ref()?
            .matches(&target)
            .then_some(self.value.as_ref())
            .flatten()
            .map(|value| super::frame_echo::Text {
                plain: &value.plain,
                styled: (value.generation == super::faces::generation())
                    .then_some(value.styled.as_deref())
                    .flatten(),
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{document::Affinity, resource::ResourceData, tui::App};

    fn navigation() -> Navigation {
        let path = Path::new("point-information.org");
        Navigation::new(
            App::new("* Point\n", path, 80, 24),
            None,
            false,
            path.to_owned(),
        )
    }

    fn at<'a>(navigation: &Navigation, position: &'a LiteralPosition) -> Target<'a> {
        Target {
            window: navigation.selected_window_ref(),
            runtime: navigation
                .displayed_identity
                .as_ref()
                .unwrap()
                .runtime()
                .unwrap(),
            source: Source {
                mode: &crate::mode::RUST_MODE,
                path: Path::new("point.rs"),
                position,
            },
        }
    }

    fn ready(controller: &mut Controller, value: Option<&str>) {
        let value = value.map(|plain| Value {
            plain: plain.to_owned(),
            styled: None,
            generation: super::super::faces::generation(),
        });
        let mut job = WorkerJob::spawn("Point information fixture", move |_| Ok(value));
        job.wait_ready();
        controller.job = Some(job);
        controller.due = None;
    }

    #[test]
    fn readiness_does_not_schedule_or_consume_a_hover_result() {
        let (release, waiting) = std::sync::mpsc::channel();
        let mut controller = Controller::default();
        assert!(!controller.result_ready());
        controller.job = Some(WorkerJob::spawn_waking("Hover readiness", move |_| {
            waiting.recv().unwrap();
            Ok(None)
        }));
        assert!(!controller.result_ready());
        assert_eq!(controller.due(), None);
        release.send(()).unwrap();
        let until = Instant::now() + Duration::from_secs(5);
        while !controller.result_ready() {
            assert!(Instant::now() < until);
            std::thread::yield_now();
        }
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..32 {
                assert!(controller.result_ready());
            }
        });
        assert_eq!(allocations, 0);
        assert!(matches!(
            controller.job.as_ref().unwrap().poll(),
            Some(Ok(None))
        ));
        controller.job = None;
        assert!(!controller.result_ready());
        assert_eq!(controller.due(), None);
    }

    #[test]
    fn a_theme_change_keeps_the_plain_reply_of_a_completed_hover() {
        let navigation = navigation();
        let resource = ResourceData::new(b"let index: usize".to_vec(), None);
        let position = LiteralPosition::new(&resource, 4, Affinity::Before).unwrap();
        let mut controller = Controller::default();
        let now = Instant::now();
        controller.poll(Some(at(&navigation, &position)), now);
        ready(&mut controller, Some("let index: usize"));
        let old_generation = super::super::faces::generation();
        assert_ne!(super::super::faces::show_emphasis_markers(), old_generation);

        controller.poll(Some(at(&navigation, &position)), now);
        assert_eq!(
            controller
                .echo(Some(at(&navigation, &position)))
                .map(|text| text.plain),
            Some("let index: usize"),
            "a completed LSP reply is retained for style-only refresh"
        );
    }

    #[test]
    fn a_theme_change_does_not_restart_an_in_flight_hover() {
        let navigation = navigation();
        let resource = ResourceData::new(b"let index: usize".to_vec(), None);
        let position = LiteralPosition::new(&resource, 4, Affinity::Before).unwrap();
        let mut controller = Controller::default();
        let now = Instant::now();
        controller.poll(Some(at(&navigation, &position)), now);
        let old_generation = super::super::faces::generation();
        let (release, waiting) = std::sync::mpsc::channel();
        controller.job = Some(WorkerJob::spawn("Delayed point information", move |_| {
            waiting.recv().unwrap();
            Ok(Some(Value {
                plain: "let index: usize".to_owned(),
                styled: Some("old colors".to_owned()),
                generation: old_generation,
            }))
        }));
        let new_generation = super::super::faces::show_emphasis_markers();
        assert_ne!(old_generation, new_generation);
        controller.poll(Some(at(&navigation, &position)), now);
        assert!(controller.job.is_some(), "the hover remains in flight");
        release.send(()).unwrap();
        controller.job.as_mut().unwrap().wait_ready();
        controller.poll(Some(at(&navigation, &position)), now);
        let echo = controller.echo(Some(at(&navigation, &position))).unwrap();
        assert_eq!(echo.plain, "let index: usize");
        assert_eq!(echo.styled, None, "old colors cannot be published");
        assert!(controller.job.is_some(), "only style work is restarted");
    }

    #[test]
    fn motion_debounces_and_ready_results_cannot_reach_a_different_point() {
        let navigation = navigation();
        let resource = ResourceData::new(b"alpha beta".to_vec(), None);
        let first = LiteralPosition::new(&resource, 0, Affinity::Before).unwrap();
        let next = LiteralPosition::new(&resource, 6, Affinity::Before).unwrap();
        let mut controller = Controller::default();
        let now = Instant::now();
        assert!(!controller.poll(Some(at(&navigation, &first)), now));
        assert_eq!(controller.due(), Some(now + IDLE_DELAY));
        let moved = now + Duration::from_millis(300);
        assert!(!controller.poll(Some(at(&navigation, &next)), moved));
        assert_eq!(controller.due(), Some(moved + IDLE_DELAY));
        ready(&mut controller, Some("let beta: usize"));
        assert!(controller.poll(Some(at(&navigation, &next)), moved));
        assert_eq!(
            controller
                .echo(Some(at(&navigation, &next)))
                .map(|text| text.plain),
            Some("let beta: usize")
        );
        assert_eq!(
            controller.echo(Some(at(&navigation, &first))),
            None,
            "drawing rejects point movement before the next owner poll"
        );
        assert_eq!(controller.due(), None);
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..32 {
                assert!(!controller.poll(Some(at(&navigation, &next)), moved));
                assert!(controller.echo(Some(at(&navigation, &next))).is_some());
            }
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    fn replaced_snapshots_and_windows_revoke_queued_hover_answers() {
        let navigation = navigation();
        let resource = ResourceData::new(b"alpha".to_vec(), None);
        let first = LiteralPosition::new(&resource, 0, Affinity::Before).unwrap();
        let replaced = ResourceData::new(b"alpha".to_vec(), None);
        let next = LiteralPosition::new(&replaced, 0, Affinity::Before).unwrap();
        let mut controller = Controller::default();
        let now = Instant::now();
        controller.poll(Some(at(&navigation, &first)), now);
        ready(&mut controller, Some("old type"));
        controller.poll(Some(at(&navigation, &next)), now);
        assert_eq!(controller.echo(Some(at(&navigation, &next))), None);
        assert!(controller.job.is_none());
        ready(&mut controller, Some("old window"));
        let mut other = at(&navigation, &next);
        other.window.window = super::super::window::WindowId::new(1, 0);
        controller.poll(Some(other), now);
        assert_eq!(controller.value, None);
        assert!(controller.job.is_none());
        controller.poll(None, now);
        assert_eq!(controller.due(), None);
        assert!(controller.capture.is_none());
    }

    #[test]
    fn empty_results_retry_later_without_an_expired_deadline() {
        let navigation = navigation();
        let resource = ResourceData::new(b"alpha".to_vec(), None);
        let position = LiteralPosition::new(&resource, 0, Affinity::Before).unwrap();
        let mut controller = Controller::default();
        let now = Instant::now();
        controller.poll(Some(at(&navigation, &position)), now);
        ready(&mut controller, None);
        assert!(controller.poll(Some(at(&navigation, &position)), now));
        assert_eq!(controller.due(), Some(now + EMPTY_RETRY));
        assert!(!controller.poll(Some(at(&navigation, &position)), now + IDLE_DELAY));
        assert!(controller.job.is_none());
    }

    #[test]
    fn real_source_facts_and_idle_polling_do_not_allocate() {
        use crate::tui::{
            motion::CursorWindow,
            navigation::{Buffer, Leave},
            SourceView,
        };
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/main.rs");
        let link = crate::tui::FileLink {
            path: path.clone(),
            revision: None,
            line: Some(1),
            column: Some(1),
            search: None,
        };
        let mut source = SourceView::open(&link, 80, 24).unwrap();
        source.put_character_point(0);
        let mut navigation = navigation();
        navigation.switch_buffer(
            (path, None),
            Buffer::Source(Box::new(source)),
            Leave::FORWARD,
        );
        let mut controller = Controller::default();
        let now = Instant::now();
        assert!(
            target(&navigation).is_some(),
            "the mode exposes exact source facts"
        );
        controller.poll(target(&navigation), now);
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..32 {
                assert!(!controller.poll(target(&navigation), now));
                assert_eq!(controller.echo(target(&navigation)), None);
            }
        });
        assert_eq!(allocations, 0);
    }
}
