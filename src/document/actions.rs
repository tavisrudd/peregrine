//! Immutable generated-action facts in prepared-text UTF-8 coordinates.
use crate::document::prepared_text::Projection;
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

    /// The Org link target an action stands for, such as
    /// `file:/a/b.rs::line:3`. The passive link preview
    /// (`core/org-link-preview-mode`) shows it while point is on the
    /// action's line and that line draws no link of its own. `None` for an
    /// action that names no link.
    fn link(&self, _action: ActionId) -> Option<&str> {
        None
    }

    fn prepare(&self, action: ActionId, permit: &WorkerPermit) -> Result<ActionDocument, String>;

    /// The producer as its concrete type, for a mode's own commands that
    /// read the facts its actions were made from (`*selections*` rows).
    /// Generic action handling never asks.
    fn as_any(&self) -> Option<&dyn std::any::Any> {
        None
    }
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
mod tests;
