//! Immutable generated-action facts in prepared-text UTF-8 coordinates.
use super::Projection;
use crate::worker::WorkerPermit;
use std::sync::Arc;

/// Opaque within one immutable action producer; never an event or source offset.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ActionId(pub(crate) u32);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct SourceAction {
    pub(crate) start: usize,
    pub(crate) end: usize,
    pub(crate) id: ActionId,
    /// Opt into the shared link mouse-face without changing action identity.
    pub(crate) hover: bool,
}

/// Selection emphasis without a dependency on UI faces.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SelectionAppearance {
    Background,
    Foreground,
}

/// Prepared content only. Activation always executes the registered generic
/// inspection command; a producer cannot name an arbitrary callback to dispatch.
/// A button action names a registered interactive command as data instead;
/// activation resolves that name and runs the command as a key bound to it
/// would, so it stays a named command with its own availability.
pub(crate) trait ActionProvider: Send + Sync {
    /// The fully qualified name of the command a button action runs, such as
    /// `core/interaction-stats-memory-sampling-start`; `None` for actions
    /// that open an inspection.
    fn button(&self, _action: ActionId) -> Option<&str> {
        None
    }

    /// Small immutable selection policy; content preparation stays worker-only.
    /// The shared preview owner applies frame policy and exact point proof.
    fn preview_on_point(&self, _action: ActionId) -> bool {
        false
    }

    fn prepare(&self, action: ActionId, permit: &WorkerPermit) -> Result<ActionDocument, String>;
    /// Producer intent only; the UI owns face identities and theme resolution.
    fn selection_appearance(
        &self,
        _action: ActionId,
        _permit: &WorkerPermit,
    ) -> SelectionAppearance {
        SelectionAppearance::Background
    }
    /// Related producer actions for a frozen inspection, prepared off-thread.
    /// Ordinary action producers have no linked selection.
    fn related_actions(
        &self,
        _action: ActionId,
        _permit: &WorkerPermit,
    ) -> Result<Vec<ActionId>, String> {
        Ok(Vec::new())
    }
}

pub(crate) struct ActionDocument {
    pub(crate) label: String,
    pub(crate) projection: Projection<'static>,
}

/// Empty ordinary projections allocate nothing. Sections share these facts
/// through their enclosing prepared document rather than cloning this vector.
#[derive(Clone, Default)]
pub(crate) struct PreparedActions {
    pub(crate) spans: Vec<SourceAction>,
    pub(crate) provider: Option<Arc<dyn ActionProvider>>,
}
impl PreparedActions {
    pub(crate) fn validate(&self, text: &str) -> Result<(), String> {
        validate_spans(text, &self.spans)?;
        if !self.spans.is_empty() && self.provider.is_none() {
            return Err("Action annotations require their immutable producer".into());
        }
        Ok(())
    }
    pub(crate) fn at(&self, byte: usize) -> Option<ActionId> {
        let index = self.spans.partition_point(|span| span.end <= byte);
        self.spans
            .get(index)
            .filter(|span| span.start <= byte && byte < span.end)
            .map(|span| span.id)
    }
}

pub(crate) fn validate_spans(text: &str, spans: &[SourceAction]) -> Result<(), String> {
    let mut end = 0;
    for span in spans {
        if span.start < end
            || span.start >= span.end
            || span.end > text.len()
            || !text.is_char_boundary(span.start)
            || !text.is_char_boundary(span.end)
        {
            return Err("Action annotations must be ordered, disjoint UTF-8 ranges".into());
        }
        end = span.end;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn action_lookup_is_exact_and_allocation_free() {
        let facts = PreparedActions {
            spans: vec![SourceAction {
                hover: false,
                start: 1,
                end: 4,
                id: ActionId(7),
            }],
            provider: None,
        };
        let (result, allocations) = crate::alloc_count::count_allocations(|| {
            (facts.at(0), facts.at(1), facts.at(3), facts.at(4))
        });
        assert_eq!(result, (None, Some(ActionId(7)), Some(ActionId(7)), None));
        assert_eq!(allocations, 0);
    }
    #[test]
    fn annotations_require_disjoint_utf8_and_a_retained_provider() {
        let span = |start, end| SourceAction {
            hover: false,
            start,
            end,
            id: ActionId(0),
        };
        assert!(validate_spans("a界b", &[span(1, 4)]).is_ok());
        assert!(validate_spans("a界b", &[span(1, 2)]).is_err());
        assert!(validate_spans("a界b", &[span(1, 4), span(3, 5)]).is_err());
        assert!(PreparedActions {
            spans: vec![span(1, 4)],
            provider: None
        }
        .validate("a界b")
        .is_err());
    }
}
