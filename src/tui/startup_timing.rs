//! Launch intent and causal identity, independent of the async loading owners.
use super::{interaction_context, interaction_timing::Tracker, Navigation};
use crate::event_trace::{self as trace, Context, Record, StartupTarget, StartupTargetKind};
use crate::navigation_target::{InitialTarget, JumpTarget};
use std::path::Path;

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
mod tests {
    use super::*;

    #[test]
    fn startup_intent_is_bounded_utf8_and_allocation_free() {
        let target = InitialTarget::Jump(JumpTarget::Heading("界".repeat(100)));
        let request = Request::new(Some(&target), true);
        assert_eq!(request.target.original_len, 300);
        assert_eq!(
            std::str::from_utf8(&request.target.value[..63])
                .unwrap()
                .chars()
                .count(),
            21
        );
        assert_eq!(request.target.value[63], 0);
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                std::hint::black_box(Request::new(Some(&target), false));
            }
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    fn startup_intent_survives_semantic_retention_and_keeps_exact_numeric_locations() {
        let target = InitialTarget::Source {
            line: usize::MAX,
            column: usize::MAX,
        };
        let request = Request::new(Some(&target), false);
        assert_eq!(request.target.line(), Some(usize::MAX as u64));
        assert_eq!(request.target.column(), Some(usize::MAX as u64));
        let mut context = super::super::interaction_event_context::EventContext::default();
        let mut records = std::collections::VecDeque::with_capacity(4);
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            context.observe(Record::StartupRequest {
                id: request.context.event_id,
                target: request.target,
            });
            context.append_records(request.context.event_id, &mut records);
        });
        assert_eq!(allocations, 0);
        assert!(
            matches!(records.front(), Some(Record::StartupRequest { id, target })
            if *id == request.context.event_id && target.line() == Some(usize::MAX as u64)
                && target.column() == Some(usize::MAX as u64))
        );
    }
}
