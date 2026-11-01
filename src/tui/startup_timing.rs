//! Launch intent and causal identity, independent of the async loading owners.
use super::{interaction_context, interaction_timing::Tracker, Navigation};
use crate::event_trace::{self as trace, Context, Record, StartupTarget, StartupTargetKind};
use crate::navigation_target::{InitialTarget, JumpTarget};
use std::path::Path;

/// Associate the initial document worker with syscall diagnostics only when
/// this existing startup trace actually records its preparation stage.
pub(crate) fn document_preparation_stage(full_usage: bool) -> Option<trace::SpanGuard> {
    let stage = trace::startup_stage("initial document preparation");
    #[cfg(target_os = "linux")]
    if full_usage && stage.is_some() {
        // The bounded child span brackets the one syscall so an external
        // diagnostic can align this worker's trace and syscall clocks.
        let identity = trace::startup_stage("startup worker thread identity");
        let tid = rustix::thread::gettid();
        let mut name = [0u8; 16];
        // SAFETY: PR_GET_NAME writes at most 16 bytes to the supplied buffer.
        // This trace-only marker also bounds the external syscall clock.
        unsafe { libc::prctl(libc::PR_GET_NAME, name.as_mut_ptr(), 0, 0, 0) };
        drop(identity);
        trace::attribute(
            "pere.startup.os_tid",
            trace::AttributeValue::U64(tid.as_raw_nonzero().get() as u64),
        );
    }
    #[cfg(not(target_os = "linux"))]
    let _ = full_usage;
    stage
}

#[derive(Clone, Copy)]
pub(super) struct Request {
    pub context: Context,
    target: StartupTarget,
}

impl Request {
    pub(super) fn new(target: Option<&InitialTarget>, zoom: bool) -> Self {
        use StartupTargetKind as Kind;
        let (kind, line, column, query) = match target {
            None => (Kind::File, None, None, ""),
            Some(InitialTarget::Jump(JumpTarget::Line(line))) => {
                (Kind::Line, Some(*line as u64), None, "")
            }
            Some(InitialTarget::Source { line, column }) => (
                Kind::SourcePosition,
                Some(*line as u64),
                Some(*column as u64),
                "",
            ),
            Some(InitialTarget::Jump(JumpTarget::Heading(query))) => {
                (Kind::Heading, None, None, query.as_str())
            }
            Some(InitialTarget::Jump(JumpTarget::Anchor(query))) => {
                (Kind::Anchor, None, None, query.as_str())
            }
            Some(InitialTarget::Jump(JumpTarget::Id(query))) => {
                (Kind::OrgId, None, None, query.as_str())
            }
            Some(InitialTarget::Search(query)) => (Kind::Search, None, None, query.as_str()),
        };
        let mut bytes = [0; 64];
        let mut end = query.len().min(bytes.len());
        while !query.is_char_boundary(end) {
            end -= 1;
        }
        bytes[..end].copy_from_slice(&query.as_bytes()[..end]);
        if let Some(line) = line {
            bytes[..8].copy_from_slice(&line.to_le_bytes());
        }
        if let Some(column) = column {
            bytes[8..16].copy_from_slice(&column.to_le_bytes());
        }
        Self {
            context: Context::root(trace::new_event_id()),
            target: StartupTarget {
                kind,
                zoom,
                value: bytes,
                stored_len: end as u8,
                original_len: query.len().min(u32::MAX as usize) as u32,
            },
        }
    }

    pub(super) fn record(self, path: &Path) {
        trace::emit(Record::StartupRequest {
            id: self.context.event_id,
            target: self.target,
        });
        trace::emit(interaction_context::resource_record(
            self.context.event_id,
            trace::ResourceRole::RequestedDestination,
            path,
        ));
    }
}

/// Record the actual provider only at the completed-result boundary. Startup
/// placeholders and detached full-parse completion do not choose this owner.
pub(super) fn destination(navigation: &Navigation, tracker: &Tracker) {
    if let Some(context) = tracker.startup_context() {
        trace::emit(Record::OwnerMode {
            id: context.event_id,
            mode: navigation.major_mode().name,
        });
        trace::emit(interaction_context::resource_record(
            context.event_id,
            trace::ResourceRole::Destination,
            navigation.telemetry_path(),
        ));
    }
}

#[cfg(test)]
mod tests;
