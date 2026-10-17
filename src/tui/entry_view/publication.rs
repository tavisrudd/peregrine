//! Accepted entry results become telemetry evidence only with a flushed image.
pub(super) use crate::event_trace::PublicationReason as Reason;
use crate::event_trace::{self, Context, PublicationStage, Record};
use std::time::Instant;

#[derive(Clone, Copy)]
struct Work {
    context: Option<Context>,
    command: Option<event_trace::CommandIdentity>,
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
                context,
                command: command_for(context),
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
        let command = command_for(context).or_else(|| {
            (context == self.request.context)
                .then_some(self.request.command)
                .flatten()
        });
        self.request.context = context;
        self.request.command = command;
        self.request.reason = reason;
    }
    /// Deferred producers carry the request owner, not the poll turn's ambient event.
    pub(super) fn enter_request(&self) -> (event_trace::ContextGuard, event_trace::CommandGuard) {
        self.enter_for(self.request.context)
    }
    pub(super) fn enter_for(
        &self,
        owner: Option<Context>,
    ) -> (event_trace::ContextGuard, event_trace::CommandGuard) {
        let command = command_for(owner).or_else(|| {
            (owner == self.request.context)
                .then_some(self.request.command)
                .flatten()
        });
        let context = owner
            .map(event_trace::context_guard)
            .unwrap_or_else(event_trace::without_context);
        let command = event_trace::command_guard(command);
        (context, command)
    }
    pub(super) fn context(&self) -> Option<Context> {
        self.request.context
    }
    pub(super) fn reason(&self) -> Reason {
        self.request.reason
    }
    pub(super) fn initial_published(&self) -> bool {
        self.initial_published
    }
    #[cfg(test)]
    pub(super) fn accepted_context(&self) -> Option<Context> {
        self.rows.and_then(|rows| rows.context)
    }
    #[cfg(test)]
    pub(super) fn preview_context(&self) -> Option<Context> {
        self.preview.and_then(|preview| preview.context)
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
            context,
            command: command_for(context),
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
            self.request.context = context;
            self.request.command = command_for(context);
            if let Some(rows) = &mut self.rows {
                rows.context = context;
            }
            if let Some(preview) = &mut self.preview {
                preview.context = context;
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
    /// A failed flush never calls this method; its staged request remains usable.
    pub(super) fn commit(&mut self, serial: Option<u64>, preview_painted: bool, at: Instant) {
        self.commit_with(serial, preview_painted, |work, stage, frame, serial| {
            let Some(context) = work.context else {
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

fn command_for(context: Option<Context>) -> Option<event_trace::CommandIdentity> {
    (context == event_trace::current())
        .then(event_trace::current_command)
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn deferred_producers_restore_exact_request_cause_without_allocating() {
        use event_trace::{CommandIdentity, EventId};
        let cause = Context::root(EventId(100));
        let identity = CommandIdentity {
            namespace: &["core"],
            mode: None,
            name: "directory-mode",
        };
        let mut evidence = {
            let _context = event_trace::context_guard(cause);
            let _command = event_trace::command_guard(Some(identity));
            Evidence::new(Some(cause))
        };
        let unrelated = Context::root(EventId(200));
        let _context = event_trace::context_guard(unrelated);
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            evidence.request(Some(cause), Reason::Discovery);
            let _scope = evidence.enter_request();
            assert_eq!(event_trace::current(), Some(cause));
            assert_eq!(event_trace::current_command(), Some(identity));
        });
        assert_eq!(allocations, 0);
        assert_eq!(event_trace::current(), Some(unrelated));
        {
            let _same_context = event_trace::context_guard(cause);
            let _no_command = event_trace::command_guard(None);
            evidence.request(Some(cause), Reason::Discovery);
            let _scope = evidence.enter_request();
            assert_eq!(event_trace::current_command(), Some(identity));
        }
        evidence.request(Some(Context::root(EventId(300))), Reason::Projection);
        let _scope = evidence.enter_request();
        assert_eq!(event_trace::current_command(), None);
    }

    #[test]
    fn only_successful_visible_generations_publish_and_replacement_restarts() {
        let mut evidence = Evidence::new(None);
        let mut labels = Vec::new();
        evidence.stage(1, true, false);
        evidence.commit_with(Some(1), false, |_, stage, _, _| labels.push(stage));
        assert!(labels.is_empty(), "opening feedback has no accepted rows");
        evidence.accept_rows(7);
        evidence.stage(1, true, false);
        evidence.commit_with(None, false, |_, stage, _, _| labels.push(stage));
        assert!(labels.is_empty());
        evidence.commit_with(Some(2), false, |_, stage, _, _| labels.push(stage));
        assert_eq!(labels, [PublicationStage::InitialContent]);
        evidence.stage(1, true, false);
        evidence.commit_with(Some(3), false, |_, stage, _, _| labels.push(stage));
        assert_eq!(labels.len(), 1);
        evidence.request(None, Reason::Discovery);
        evidence.accept_rows(8);
        evidence.stage(1, true, false);
        evidence.commit_with(Some(4), false, |work, stage, _, _| {
            assert_eq!(work.reason, Reason::Discovery);
            labels.push(stage)
        });
        assert_eq!(labels[1], PublicationStage::UpdatedContent);
        let mut replacement = Evidence::new(None);
        replacement.accept_rows(0);
        replacement.stage(1, true, false);
        replacement.commit_with(Some(5), false, |_, stage, _, _| labels.push(stage));
        assert_eq!(labels[2], PublicationStage::InitialContent);
    }
    #[test]
    fn preview_waits_for_matching_painted_candidate_and_warm_commits_allocate_nothing() {
        let mut evidence = Evidence::new(None);
        evidence.select_preview(None);
        evidence.stage(1, true, true);
        evidence.commit_with(Some(1), false, |_, _, _, _| panic!("old preview"));
        evidence.stage(1, true, true);
        let mut count = 0;
        evidence.commit_with(Some(2), true, |_, stage, _, _| {
            assert_eq!(stage, PublicationStage::Preview);
            count += 1;
        });
        assert_eq!(count, 1);
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for serial in 3..35 {
                evidence.stage(1, true, true);
                evidence.commit(Some(serial), true, Instant::now());
            }
        });
        assert_eq!(allocations, 0);
    }
}
