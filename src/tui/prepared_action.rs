//! One named inspection behavior over immutable producer action facts.
use super::{
    App,
    navigation::{Buffer, DocumentBuffer},
    preview::{Landing, PreparationIdentity, Request, Target, TargetPreparation},
};
use crate::mode::ModeCapabilities as _;
use crate::position::Affinity;
use crate::{
    document::actions::{ActionId, ActionProvider},
    worker::WorkerPermit,
};
use std::sync::Arc;

#[derive(Clone)]
pub(super) struct Action {
    pub(super) provider: Arc<dyn ActionProvider>,
    pub(super) id: ActionId,
}
impl Action {
    pub(super) fn identity(&self) -> PreparationIdentity {
        PreparationIdentity {
            producer: crate::command_name::Name::core("inspect-action"),
            revision: Arc::as_ptr(&self.provider) as *const () as usize as u64,
            options: u64::from(self.id.0),
        }
    }
    pub(super) fn target(&self) -> Target {
        Target {
            key: ("*inspection*".into(), None),
            landing: Landing::Start,
            text: None,
            preparation: Some(Arc::new(Preparation(self.clone()))),
            search: None,
        }
    }
}
/// Worker-prepared membership tied to its immutable producer. Window-local
/// inspection lifetime owns this overlay; it never modifies buffer contents.
pub(super) struct Selection {
    provider: Arc<dyn ActionProvider>,
    actions: Vec<SelectedAction>,
}
struct SelectedAction {
    id: ActionId,
    face: crate::faces::FaceId,
}
impl Selection {
    pub(super) fn paint(
        &self,
        actions: &[crate::render::RowAction],
        canvas: &mut super::canvas::CanvasRegion<'_>,
        row: usize,
    ) {
        for action in actions {
            if let Ok(index) = self
                .actions
                .binary_search_by_key(&action.id.0, |selection| selection.id.0)
            {
                canvas.patch(
                    row,
                    action.start,
                    action.end,
                    super::canvas::Patch::face(&self.actions[index].face),
                );
            }
        }
    }

    pub(super) fn matches(&self, provider: &Arc<dyn ActionProvider>) -> bool {
        Arc::ptr_eq(&self.provider, provider)
    }
    #[cfg(test)]
    pub(super) fn contains(&self, provider: &Arc<dyn ActionProvider>, id: ActionId) -> bool {
        self.matches(provider)
            && self
                .actions
                .binary_search_by_key(&id.0, |action| action.id.0)
                .is_ok()
    }
}
struct Preparation(Action);
impl TargetPreparation for Preparation {
    fn identity(&self) -> PreparationIdentity {
        // The request retains this immutable producer. Its allocation cannot
        // be reused while any prepared target with this identity survives.
        self.0.identity()
    }
    fn prepare(&self, permit: &WorkerPermit, request: &Request) -> Result<Buffer, String> {
        permit.check()?;
        let mut content = self.0.provider.prepare(self.0.id, permit)?;
        // Unqualified nested IDs belong to this producer. An explicit nested
        // provider is a distinct authority and must remain attached unchanged.
        if !content.projection.actions.spans.is_empty()
            && content.projection.actions.provider.is_none()
        {
            content.projection.actions.provider = Some(self.0.provider.clone());
        }
        let document = crate::document::OutlineDocument::from_projection(
            request.registry.modes.inspection(),
            content.projection,
        )?;
        let mut app = App::from_document_in(
            &document,
            std::path::Path::new(&content.label),
            request.width,
            request.height,
            &request.registry.modes,
        );
        let mut related = self.0.provider.related_actions(self.0.id, permit)?;
        related.sort_unstable_by_key(|action| action.0);
        related.dedup();
        if !related.is_empty() {
            app.action_selection = Some(Arc::new(Selection {
                provider: self.0.provider.clone(),
                actions: related
                    .into_iter()
                    .map(|id| SelectedAction {
                        id,
                        face: match self.0.provider.selection_appearance(id, permit) {
                            crate::document::actions::SelectionAppearance::Background => {
                                crate::faces::LINK_HOVER
                            }
                            crate::document::actions::SelectionAppearance::Foreground => {
                                crate::faces::STATS_DISTRIBUTION_SELECTED
                            }
                        },
                    })
                    .collect(),
            }));
        }
        permit.check()?;
        Ok(Buffer::Document(Box::new(DocumentBuffer::new(
            app, document,
        ))))
    }
}
impl App {
    /// The named command a button action at `byte` runs, resolved from its
    /// qualified name among the commands `M-x` can run.
    pub(super) fn prepared_button(
        &self,
        byte: usize,
        registry: &super::keymap::registry::Registry,
    ) -> Option<super::keymap::Command> {
        let action = self.prepared_action(byte)?;
        let name = action.provider.button(action.id)?;
        registry.lookup(name)
    }

    pub(super) fn prepared_button_at_point(
        &self,
        registry: &super::keymap::registry::Registry,
    ) -> Option<super::keymap::Command> {
        self.prepared_button(self.exact_point()?.byte(), registry)
    }

    /// The first action on point's line of the prepared text and its
    /// producer: the action a generated row stands for, wherever point is
    /// on that row. Documents without an action producer answer at once.
    pub(super) fn action_on_point_line(
        &self,
    ) -> Option<(
        &crate::document::actions::SourceAction,
        &Arc<dyn ActionProvider>,
    )> {
        let document = self.buffer.prepared_document();
        let actions = document.actions();
        let provider = actions.provider.as_ref()?;
        let text: &str = document;
        let byte = self.exact_point()?.byte().min(text.len());
        let bytes = text.as_bytes();
        let start = bytes[..byte]
            .iter()
            .rposition(|byte| *byte == b'\n')
            .map_or(0, |at| at + 1);
        let end = bytes[byte..]
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(text.len(), |at| byte + at);
        let index = actions.spans.partition_point(|span| span.end <= start);
        let span = actions.spans.get(index).filter(|span| span.start < end)?;
        Some((span, provider))
    }

    /// Put point at the start of action `id`'s line, keeping it on screen;
    /// nothing changes when the text has no such action.
    pub(super) fn land_on_action(&mut self, id: ActionId) {
        use super::motion::PointMotion as _;
        let document = self.buffer.prepared_document();
        let Some(span) = document.actions().spans.iter().find(|span| span.id == id) else {
            return;
        };
        let Some(row) = document
            .position(span.start, Affinity::After)
            .and_then(|position| {
                self.view
                    .row_for_position(document, self.source_byte_base(), &position)
            })
        else {
            return;
        };
        self.set_point_row(row);
        self.keep_point_visible();
    }

    pub(super) fn prepared_action(&self, byte: usize) -> Option<Action> {
        let document = self.buffer.prepared_document();
        let id = document.mode().actions()?.action(document, byte)?;
        Some(Action {
            provider: document.actions().provider.as_ref()?.clone(),
            id,
        })
    }
}

#[cfg(test)]
mod tests;
