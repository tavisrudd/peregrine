//! Accepted entry results become telemetry evidence only with a flushed image.
pub(super) use crate::event_trace::PublicationReason as Reason;
use crate::event_trace::{self, Context, DeferredOwner, PublicationStage, Record};
use std::time::Instant;

#[derive(Clone, Copy)]
struct Work {
    owner: DeferredOwner,
    reason: Reason,
    generation: u64,
}
#[derive(Clone, Copy)]
struct Staged {
    frame: u64,
    rows: Option<Work>,
    preview: Option<Work>,
}
pub(super) struct Evidence {
    request: Work,
    rows: Option<Work>,
    published_rows: Option<u64>,
    initial_published: bool,
    preview: Option<Work>,
    preview_generation: u64,
    staged: Option<Staged>,
}
impl Evidence {
    pub(super) fn new(context: Option<Context>) -> Self {
        Self {
            request: Work {
                owner: DeferredOwner::of(context),
                reason: Reason::Open,
                generation: 0,
            },
            rows: None,
            published_rows: None,
            initial_published: false,
            preview: None,
            preview_generation: 0,
            staged: None,
        }
    }
    pub(super) fn request(&mut self, context: Option<Context>, reason: Reason) {
        self.request.owner = self.request.owner.retarget(context);
        self.request.reason = reason;
    }
    /// Deferred producers carry the request owner, not the poll turn's ambient event.
    pub(super) fn enter_request(&self) -> event_trace::OwnerGuard {
        self.enter_for(self.request.owner.context())
    }
    pub(super) fn enter_for(&self, owner: Option<Context>) -> event_trace::OwnerGuard {
        self.request.owner.retarget(owner).enter()
    }
    pub(super) fn context(&self) -> Option<Context> {
        self.request.owner.context()
    }
    pub(super) fn reason(&self) -> Reason {
        self.request.reason
    }
    pub(super) fn initial_published(&self) -> bool {
        self.initial_published
    }
    #[cfg(test)]
    pub(super) fn accepted_context(&self) -> Option<Context> {
        self.rows.and_then(|rows| rows.owner.context())
    }
    #[cfg(test)]
    pub(super) fn preview_context(&self) -> Option<Context> {
        self.preview.and_then(|preview| preview.owner.context())
    }
    pub(super) fn has_rows(&self) -> bool {
        self.rows.is_some()
    }
    pub(super) fn accept_rows(&mut self, generation: u64) {
        self.rows = Some(Work {
            generation,
            ..self.request
        });
    }
    pub(super) fn select_preview(&mut self, context: Option<Context>) {
        self.preview_generation = self.preview_generation.wrapping_add(1);
        self.preview = Some(Work {
            owner: DeferredOwner::of(context),
            reason: Reason::Selection,
            generation: self.preview_generation,
        });
    }
    pub(super) fn clear_preview(&mut self) {
        self.preview = None;
    }
    pub(super) fn preview_pending(&self) -> bool {
        self.preview.is_some()
    }
    pub(super) fn reset_initial_context(&mut self, context: Option<Context>) {
        if !self.initial_published {
            self.request.owner = DeferredOwner::of(context);
            if let Some(rows) = &mut self.rows {
                rows.owner = self.request.owner;
            }
            if let Some(preview) = &mut self.preview {
                preview.owner = self.request.owner;
            }
        }
    }
    pub(super) fn stage(&mut self, frame: u64, rows_visible: bool, preview_ready: bool) {
        self.staged = Some(Staged {
            frame,
            rows: rows_visible
                .then_some(self.rows)
                .flatten()
                .filter(|rows| self.published_rows != Some(rows.generation)),
            preview: preview_ready.then_some(self.preview).flatten(),
        });
    }
    pub(super) fn discard_staged(&mut self) {
        self.staged = None;
    }
    /// Only a matching successful flush publishes. Failure retains the request.
    pub(super) fn commit(&mut self, serial: Option<u64>, preview_painted: bool, at: Instant) {
        self.commit_with(serial, preview_painted, |work, stage, frame, serial| {
            let Some(context) = work.owner.context() else {
                return;
            };
            event_trace::emit(Record::ResultPublication {
                context,
                stage,
                reason: work.reason,
                generation: work.generation,
                frame,
                serial,
                at,
            });
        });
    }
    fn commit_with(
        &mut self,
        serial: Option<u64>,
        preview_painted: bool,
        mut emit: impl FnMut(Work, PublicationStage, u64, u64),
    ) {
        let Some(serial) = serial else {
            self.discard_staged();
            return;
        };
        let Some(staged) = self.staged.take() else {
            return;
        };
        if let Some(rows) = staged.rows {
            let stage = if self.initial_published {
                PublicationStage::UpdatedContent
            } else {
                PublicationStage::InitialContent
            };
            emit(rows, stage, staged.frame, serial);
            self.published_rows = Some(rows.generation);
            self.initial_published = true;
        }
        if let Some(preview) = staged.preview.filter(|_| preview_painted) {
            emit(preview, PublicationStage::Preview, staged.frame, serial);
            self.preview = None;
        }
    }
}

#[cfg(test)]
mod tests;
