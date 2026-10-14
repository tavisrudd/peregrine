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
    job: Option<WorkerJob<Option<String>>>,
    value: Option<String>,
}

impl Controller {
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
            self.job = None;
            self.value = result.ok().flatten();
            self.due = self.value.is_none().then_some(now + EMPTY_RETRY);
            changed = true;
        }
        if self.due.is_some_and(|due| due <= now) {
            self.due = None;
            if let Some(target) = target {
                let mode = target.source.mode;
                let path = target.source.path.to_owned();
                let position = target.source.position.clone();
                self.job = Some(WorkerJob::spawn_waking(
                    "Point type information",
                    move |permit| {
                        let root = crate::document::project_root_with_permit(&path, permit)?
                            .unwrap_or_else(|| path.parent().unwrap_or(Path::new(".")).to_owned());
                        crate::xref::lsp::hover(
                            mode,
                            &root,
                            &path,
                            &position.resource().bytes,
                            position.byte(),
                            permit,
                        )
                    },
                ));
            }
        }
        changed
    }

    /// Drawing validates again: input may have moved point after early polling.
    pub(super) fn echo(&self, target: Option<Target<'_>>) -> Option<&str> {
        let target = target?;
        self.capture
            .as_ref()?
            .matches(&target)
            .then_some(self.value.as_deref())
            .flatten()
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
        let value = value.map(str::to_owned);
        let mut job = WorkerJob::spawn("Point information fixture", move |_| Ok(value));
        job.wait_ready();
        controller.job = Some(job);
        controller.due = None;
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
            controller.echo(Some(at(&navigation, &next))),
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
