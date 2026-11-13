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
    mode: &'static MajorMode,
}

impl Capture {
    fn matches(&self, target: &Target<'_>) -> bool {
        self.window == target.window
            && self.runtime == target.runtime
            && self.position == *target.source.position
            && std::ptr::eq(self.mode, target.source.mode)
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
                mode: target.source.mode,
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
                let syntax = super::faces::syntax_colours();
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
                            styled: super::highlight_excerpt(
                                &plain,
                                &path,
                                syntax.theme,
                                mode,
                                Some(syntax),
                                permit,
                            ),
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
mod tests;
