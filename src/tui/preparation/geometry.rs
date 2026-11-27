//! One staged projection slot, with cancellable window preparation before admission.
use super::*;
use crate::document::mode::runtime;
use crate::faces;
use crate::worker::{WorkerJob, WorkerPermit};

pub(in crate::tui) struct StageSlot {
    receiver: Option<crate::worker::UiReceiver<App>>,
    producer: Option<WorkerJob<App>>,
    preparing: Option<WorkerJob<PreparedStage>>,
    disconnected: bool,
    invalidated: bool,
    #[cfg(any(test, feature = "ext"))]
    transaction: Option<FoldTransaction>,
    #[cfg(any(test, feature = "ext"))]
    transaction_origin: Option<Capture>,
}

/// Absolute visibility intent prepared privately before canonical publication.
/// Ordinary geometry stages keep their existing eager-command semantics.
#[cfg(any(test, feature = "ext"))]
#[derive(Clone)]
pub(super) struct FoldTransaction {
    pub(super) folded: Folds,
    pub(super) landing: FoldLanding,
    #[cfg(feature = "ext")]
    pub(super) effects: Option<Arc<pere_core::command_effect::Effects>>,
}
pub(in crate::tui) enum StagePoll {
    Pending,
    Ready(Box<PreparedStage>),
    Failed,
    Superseded,
}
impl From<crate::worker::UiReceiver<App>> for StageSlot {
    fn from(receiver: crate::worker::UiReceiver<App>) -> Self {
        Self {
            receiver: Some(receiver),
            producer: None,
            preparing: None,
            disconnected: false,
            invalidated: false,
            #[cfg(any(test, feature = "ext"))]
            transaction: None,
            #[cfg(any(test, feature = "ext"))]
            transaction_origin: None,
        }
    }
}

struct Capture {
    state: document_view::reload::State,
    resource: Arc<crate::resource::ResourceData>,
    runtime: runtime::Runtime,
    size: ScreenSize,
    section: (usize, usize, usize),
    headings: crate::render::HeadingDisplay,
    theme: u64,
    picker_rows: Option<usize>,
    picker_contents_only: bool,
    companion_preview: bool,
    tree_share: Option<window::TreeShare>,
    landing: Option<Option<usize>>,
    #[cfg(any(test, feature = "ext"))]
    transaction: Option<FoldTransaction>,
}
impl Capture {
    fn new(app: &mut App) -> Self {
        Self {
            state: document_view::reload::State::capture_geometry(app),
            resource: app.buffer.resource().clone(),
            runtime: app.buffer.runtime().clone(),
            size: ScreenSize {
                width: app.width,
                height: app.height,
            },
            section: (
                app.source_byte_base(),
                app.source_line_base,
                app.source.len(),
            ),
            headings: app.paragraph_layout.with_session_headings().headings(),
            theme: faces::generation(),
            picker_rows: app.picker_rows,
            picker_contents_only: app.picker_contents_only,
            companion_preview: app.companion_preview,
            tree_share: app.tree_share,
            landing: app
                .search_stage
                .map(|stage| stage.landing.map(|line| line + app.source_line_base))
                .or_else(|| {
                    app.stage_landing
                        .map(|line| Some(line + app.source_line_base))
                }),
            #[cfg(any(test, feature = "ext"))]
            transaction: None,
        }
    }
    fn same_owner(&self, app: &App) -> bool {
        Arc::ptr_eq(&self.resource, app.buffer.resource())
            && self.runtime.same(app.buffer.runtime())
            && self.state.same_preparation(app)
    }
    fn still_current(&self, app: &mut App) -> bool {
        self.same_owner(app)
            && self.section
                == (
                    app.source_byte_base(),
                    app.source_line_base,
                    app.source.len(),
                )
            && self.theme == faces::generation()
            && self.headings == app.paragraph_layout.with_session_headings().headings()
            && self.picker_rows == app.picker_rows
            && self.picker_contents_only == app.picker_contents_only
            && self.companion_preview == app.companion_preview
            && self.tree_share == app.tree_share
            && self.landing
                == app
                    .search_stage
                    .map(|stage| stage.landing.map(|line| line + app.source_line_base))
                    .or_else(|| {
                        app.stage_landing
                            .map(|line| Some(line + app.source_line_base))
                    })
            && self.state.still_current(app, false, true)
    }
    fn prepare(self, mut next: App, permit: &WorkerPermit) -> Result<PreparedStage, String> {
        permit.check()?;
        let target_start = next.source_byte_base();
        let target_end = target_start + next.source.len();
        let current_end = self.section.0 + self.section.2;
        if target_start > self.section.0 || target_end < current_end {
            // A retained section cannot serve a disjoint current window.
            // Rebuild from the same canonical preparation, never raw input.
            next = App::from_document_with_runtime(
                &next.buffer.prepared_document().whole(),
                next.buffer.path(),
                self.size.width,
                self.size.height,
                self.runtime.clone(),
            );
            permit.check()?;
        }
        next.width = self.size.width;
        next.height = self.size.height;
        next.picker_rows = self.picker_rows;
        next.picker_contents_only = self.picker_contents_only;
        next.tree_share = self.tree_share;
        let baseline = self
            .state
            .prepare_geometry(&mut next, self.landing.flatten(), permit)?;
        next.companion_preview = self.companion_preview;
        #[cfg(feature = "ext")]
        let mut marks = Vec::new();
        #[cfg(any(test, feature = "ext"))]
        if let Some(edit) = &self.transaction {
            // prepare_geometry detached canonical authority. Reflow can fail or
            // be cancelled without publishing any part of this command.
            if next.folded != edit.folded {
                next.apply_folds(edit.folded.clone(), edit.landing);
            }
            #[cfg(feature = "ext")]
            if let Some(effects) = &edit.effects {
                marks = buffer::CommandEffects::command_apply(&mut next, effects);
            }
        }
        permit.check()?;
        Ok(PreparedStage {
            next,
            capture: self,
            baseline,
            #[cfg(feature = "ext")]
            marks,
        })
    }
}

pub(in crate::tui) struct PreparedStage {
    next: App,
    capture: Capture,
    baseline: Folds,
    #[cfg(feature = "ext")]
    marks: Vec<Mark>,
}
impl PreparedStage {
    /// A caller may hold readiness across input; installation checks again.
    pub(in crate::tui) fn install(self: Box<Self>, app: &mut App) -> Result<bool, Box<Self>> {
        if !self.capture.still_current(app) {
            return Err(self);
        }
        let done = self.next.loading.is_none();
        #[cfg(feature = "ext")]
        let marks = self.marks.clone();
        let Self { next, baseline, .. } = *self;
        next.install_prepared_stage(app, baseline);
        #[cfg(feature = "ext")]
        for mark in marks {
            app.push_mark(mark);
        }
        Ok(done)
    }
}
impl StageSlot {
    #[cfg(feature = "ext")]
    pub(in crate::tui) fn result_ready(&self) -> bool {
        self.invalidated
            || self.producer.as_ref().is_some_and(WorkerJob::result_ready)
            || self.preparing.as_ref().is_some_and(WorkerJob::result_ready)
    }
    pub(super) fn from_producer(producer: WorkerJob<App>) -> Self {
        Self {
            receiver: None,
            producer: Some(producer),
            preparing: None,
            disconnected: false,
            invalidated: false,
            #[cfg(any(test, feature = "ext"))]
            transaction: None,
            #[cfg(any(test, feature = "ext"))]
            transaction_origin: None,
        }
    }

    /// The producer and restoration worker remain the ordinary stage owners.
    /// Only the time at which canonical folds become authoritative differs.
    #[cfg(any(test, feature = "ext"))]
    pub(super) fn with_transaction(mut self, app: &mut App, transaction: FoldTransaction) -> Self {
        self.transaction = Some(transaction);
        self.transaction_origin = Some(Capture::new(app));
        self
    }

    /// Keep queued Apps owned until the detached slot is dropped on a worker.
    pub(in crate::tui) fn cancel(&self) {
        if let Some(job) = &self.producer {
            job.cancel();
        }
        if let Some(job) = &self.preparing {
            job.cancel();
        }
    }

    fn start(&mut self, next: App, app: &mut App) {
        #[cfg(any(test, feature = "ext"))]
        if self
            .transaction_origin
            .as_ref()
            .is_some_and(|origin| !origin.still_current(app))
        {
            self.invalidated = true;
            return;
        }
        if !Arc::ptr_eq(next.buffer.resource(), app.buffer.resource())
            || !next.buffer.runtime().same(app.buffer.runtime())
            || !next
                .buffer
                .prepared_document()
                .shares_prepared(app.buffer.prepared_document())
        {
            self.preparing = None;
            self.invalidated = true;
            return;
        }
        let capture = Capture::new(app);
        #[cfg(any(test, feature = "ext"))]
        let capture = Capture {
            transaction: self.transaction.clone(),
            ..capture
        };
        self.preparing = Some(WorkerJob::spawn_waking(
            "Window search preparation",
            move |permit| capture.prepare(next, permit),
        ));
    }
    pub(in crate::tui) fn retry(&mut self, prepared: Box<PreparedStage>, app: &mut App) {
        if prepared.capture.same_owner(app) {
            self.start(prepared.next, app);
        } else {
            self.preparing = None;
            self.invalidated = true;
        }
    }
    pub(in crate::tui) fn poll(&mut self, app: &mut App) -> StagePoll {
        if self.invalidated {
            return StagePoll::Superseded;
        }
        // A newer loading projection supersedes pending window preparation.
        let incoming = if let Some(job) = &self.producer {
            match job.poll() {
                Some(Ok(next)) => {
                    self.producer = None;
                    self.disconnected = true;
                    Some(next)
                }
                Some(Err(_)) => {
                    self.producer = None;
                    self.disconnected = true;
                    return StagePoll::Failed;
                }
                None => None,
            }
        } else if let Some(receiver) = &self.receiver {
            match receiver.try_recv() {
                Ok(next) => Some(next),
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.disconnected = true;
                    None
                }
                Err(mpsc::TryRecvError::Empty) => None,
            }
        } else {
            None
        };
        if let Some(next) = incoming {
            self.start(next, app);
            return if self.invalidated {
                StagePoll::Superseded
            } else {
                StagePoll::Pending
            };
        }
        let Some(job) = &self.preparing else {
            return if self.disconnected {
                StagePoll::Failed
            } else {
                StagePoll::Pending
            };
        };
        match job.poll() {
            Some(Ok(prepared)) => {
                self.preparing = None;
                if !prepared.capture.same_owner(app) {
                    self.invalidated = true;
                    return StagePoll::Superseded;
                }
                if prepared.capture.still_current(app) {
                    StagePoll::Ready(Box::new(prepared))
                } else {
                    #[cfg(any(test, feature = "ext"))]
                    if self.transaction.is_some() {
                        self.invalidated = true;
                        return StagePoll::Superseded;
                    }
                    self.retry(Box::new(prepared), app);
                    StagePoll::Pending
                }
            }
            Some(Err(_)) => {
                self.preparing = None;
                StagePoll::Failed
            }
            None => StagePoll::Pending,
        }
    }
    /// Wait for a resize producer or its current preparation to publish,
    /// leaving admission and installation to the ordinary geometry poll.
    #[cfg(test)]
    pub(in crate::tui) fn wait_ready(&mut self) {
        if self.invalidated {
            return;
        }
        if let Some(job) = self.preparing.as_mut() {
            job.wait_ready();
        } else if let Some(job) = self.producer.as_mut() {
            job.wait_ready();
        } else if let Some(Ok(next)) = self.receiver.as_ref().map(|receiver| receiver.recv()) {
            // Resize producers publish one App and disconnect. Preserve that
            // result for poll, just as WorkerJob::wait_ready does for its owner.
            let (send, receive) = crate::worker::ui_channel(crate::wake::WORKER_RESULTS);
            send.send(next).unwrap();
            self.receiver = Some(receive);
        }
    }

    #[cfg(test)]
    pub(in crate::tui) fn adopt_for_test(next: App, app: &mut App) {
        // Legacy projection fixtures supply independently prepared Apps.
        // Test the same restoration/checked installation kernel directly;
        // StageSlot tests separately exercise real producer admission.
        Box::new(
            Capture::new(app)
                .prepare(next, &WorkerPermit::for_test())
                .unwrap(),
        )
        .install(app)
        .unwrap_or_else(|_| panic!("unchanged test stage was rejected"));
    }
    #[cfg(test)]
    pub(in crate::tui) fn recv(self) -> Result<App, mpsc::RecvError> {
        if let Some(job) = self.producer {
            job.wait_result().map_err(|_| mpsc::RecvError)
        } else {
            self.receiver.unwrap().recv()
        }
    }
    #[cfg(test)]
    pub(in crate::tui) fn recv_timeout(
        self,
        duration: Duration,
    ) -> Result<App, mpsc::RecvTimeoutError> {
        if let Some(job) = self.producer {
            let until = std::time::Instant::now() + duration;
            loop {
                if let Some(result) = job.poll() {
                    return result.map_err(|_| mpsc::RecvTimeoutError::Disconnected);
                }
                if std::time::Instant::now() >= until {
                    return Err(mpsc::RecvTimeoutError::Timeout);
                }
                std::thread::yield_now();
            }
        } else {
            self.receiver.unwrap().recv_timeout(duration)
        }
    }
    #[cfg(test)]
    pub(in crate::tui) fn try_recv(&self) -> Result<App, mpsc::TryRecvError> {
        if let Some(job) = &self.producer {
            job.poll().map_or(Err(mpsc::TryRecvError::Empty), |r| {
                r.map_err(|_| mpsc::TryRecvError::Disconnected)
            })
        } else {
            self.receiver.as_ref().unwrap().try_recv()
        }
    }
}

#[cfg(test)]
mod tests;
