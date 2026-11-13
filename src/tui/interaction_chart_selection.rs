//! Frozen chart membership and lazy exact-event inspection content.
use super::{
    interaction_details::RecentEvent,
    interaction_statistics::{format_us, Outcome},
};
use crate::{
    document::actions::{ActionDocument, ActionId, ActionProvider, SourceAction},
    event_trace::Record,
    org_node::{write_document, OrgBlock, OrgNode, Spacing, StyledLine},
    worker::WorkerPermit,
};
use std::{collections::VecDeque, ops::Range, sync::Arc};

pub(super) struct FrozenDetails {
    pub(super) trace: VecDeque<Record>,
    pub(super) samples: Vec<RecentEvent>,
    /// The catalog of the session whose request froze these details.
    pub(super) catalog: Arc<crate::mode::Catalog>,
}
struct Group {
    label: String,
    /// A button's qualified command name; buttons have no members.
    button: Option<&'static str>,
    members: Range<usize>,
    selection_appearance: crate::document::actions::SelectionAppearance,
}
struct Data {
    frozen: Arc<FrozenDetails>,
    groups: Vec<Group>,
    members: Vec<usize>,
}
pub(super) struct Builder {
    data: Data,
}
impl Builder {
    pub(super) fn new(frozen: Arc<FrozenDetails>) -> Self {
        Self {
            data: Data {
                frozen,
                groups: Vec::new(),
                members: Vec::new(),
            },
        }
    }
    /// Membership refers to exact ordinal positions in this frozen sample set.
    /// The one packed arena is retained; no nested member vectors survive.
    pub(super) fn group(
        &mut self,
        label: String,
        members: impl IntoIterator<Item = usize>,
    ) -> Option<ActionId> {
        self.styled_group(
            label,
            members,
            crate::document::actions::SelectionAppearance::Background,
        )
    }
    pub(super) fn styled_group(
        &mut self,
        label: String,
        members: impl IntoIterator<Item = usize>,
        selection_appearance: crate::document::actions::SelectionAppearance,
    ) -> Option<ActionId> {
        let start = self.data.members.len();
        self.data
            .members
            .extend(members.into_iter().filter(|index| {
                self.data
                    .frozen
                    .samples
                    .get(*index)
                    .is_some_and(|sample| sample.outcome == Outcome::Presented)
            }));
        self.data.members[start..].sort_unstable_by_key(|index| {
            let sample = self.data.frozen.samples[*index];
            (std::cmp::Reverse(sample.elapsed_us), sample.ordinal)
        });
        if start == self.data.members.len() {
            return None;
        }
        let id =
            ActionId(u32::try_from(self.data.groups.len()).expect("bounded chart action count"));
        self.data.groups.push(Group {
            label,
            button: None,
            selection_appearance,
            members: start..self.data.members.len(),
        });
        Some(id)
    }
    /// A button that runs the named command when activated. It opens no
    /// inspection and selects no chart members.
    pub(super) fn button(&mut self, label: String, command: &'static str) -> ActionId {
        let id =
            ActionId(u32::try_from(self.data.groups.len()).expect("bounded chart action count"));
        let members = self.data.members.len()..self.data.members.len();
        self.data.groups.push(Group {
            label,
            button: Some(command),
            selection_appearance: crate::document::actions::SelectionAppearance::Background,
            members,
        });
        id
    }
    pub(super) fn sample_us(&self, index: usize) -> Option<u64> {
        self.data
            .frozen
            .samples
            .get(index)
            .map(|sample| sample.elapsed_us)
    }
    pub(super) fn finish(self) -> Arc<dyn ActionProvider> {
        Arc::new(Provider {
            data: super::entry_view::Retired::new(self.data),
        })
    }
}
struct Provider {
    data: super::entry_view::Retired<Data>,
}
fn action_line(text: String, id: ActionId) -> StyledLine {
    let end = text.len();
    StyledLine {
        text,
        faces: vec![crate::mode::SourceFace {
            start: 0,
            end,
            face: super::faces::LINK,
            background: None,
        }],
        actions: vec![SourceAction {
            hover: true,
            start: 0,
            end,
            id,
        }],
    }
}
impl ActionProvider for Provider {
    fn preview_on_point(&self, action: ActionId) -> bool {
        // Chart cells opt in; buttons and contributor links in the detail
        // document do not.
        self.data
            .groups
            .get(action.0 as usize)
            .is_some_and(|group| group.button.is_none())
    }

    fn button(&self, action: ActionId) -> Option<&str> {
        self.data.groups.get(action.0 as usize)?.button
    }

    fn selection_appearance(
        &self,
        action: ActionId,
        _permit: &WorkerPermit,
    ) -> crate::document::actions::SelectionAppearance {
        self.data.groups.get(action.0 as usize).map_or(
            crate::document::actions::SelectionAppearance::Background,
            |group| group.selection_appearance,
        )
    }
    fn related_actions(
        &self,
        action: ActionId,
        permit: &WorkerPermit,
    ) -> Result<Vec<ActionId>, String> {
        permit.check()?;
        let data = &*self.data;
        let mut selected = vec![false; data.frozen.samples.len()];
        let index = action.0 as usize;
        if let Some(group) = data.groups.get(index) {
            for member in &data.members[group.members.clone()] {
                selected[*member] = true;
            }
        } else {
            let sample = index
                .checked_sub(data.groups.len())
                .and_then(|membership| data.members.get(membership))
                .ok_or("Unknown frozen selection")?;
            selected[*sample] = true;
        }
        let mut actions = Vec::with_capacity(data.groups.len());
        for (index, group) in data.groups.iter().enumerate() {
            permit.check()?;
            if data.members[group.members.clone()]
                .iter()
                .any(|member| selected[*member])
            {
                actions.push(ActionId(index as u32));
            }
        }
        Ok(actions)
    }

    fn prepare(&self, action: ActionId, permit: &WorkerPermit) -> Result<ActionDocument, String> {
        permit.check()?;
        let data = &*self.data;
        let index = action.0 as usize;
        if let Some(group) = data.groups.get(index) {
            if group.button.is_some() {
                return Err("A button runs its command rather than opening details".into());
            }
            if group.members.len() == 1
                && data.frozen.samples[data.members[group.members.start]]
                    .event_id
                    .is_some()
            {
                return self.prepare(
                    ActionId((data.groups.len() + group.members.start) as u32),
                    permit,
                );
            }
            let mut node = OrgNode::new(None, group.label.as_str());
            node.body.push(OrgBlock::Paragraph(vec![format!("{} retained contributors, slowest first. Select an event. Click outside or C-g to close.",group.members.len()).into()]));
            let contexts =
                super::interaction_details::contributor_contexts(&data.frozen.trace, permit)?;
            let mut lines = Vec::with_capacity(group.members.len());
            for membership in group.members.clone() {
                permit.check()?;
                let sample = data.frozen.samples[data.members[membership]];
                let context = sample.event_id.and_then(|id| contexts.get(&id));
                let mode = context.map_or("mode unavailable", |context| context.mode.as_str());
                let label = if sample.kind == super::interaction_statistics::Kind::Key {
                    let key = context.map_or("key unavailable", |context| context.key.as_str());
                    format!(
                        "#{} · {key} · {mode} · {}",
                        sample.ordinal,
                        format_us(sample.elapsed_us)
                    )
                } else if matches!(
                    sample.kind,
                    super::interaction_statistics::Kind::Mouse
                        | super::interaction_statistics::Kind::Wheel
                ) {
                    let gesture = context
                        .and_then(|context| context.mouse.as_deref())
                        .unwrap_or("mouse gesture unavailable");
                    let target = context.map_or("target unavailable", |context| context.target);
                    format!(
                        "#{} · {gesture} · {target} · {}",
                        sample.ordinal,
                        format_us(sample.elapsed_us)
                    )
                } else {
                    let mode = context
                        .filter(|context| context.mode_present)
                        .map(|context| format!(" · {}", context.mode))
                        .unwrap_or_default();
                    format!(
                        "#{} · {} · {}{mode}",
                        sample.ordinal,
                        sample.kind.name(),
                        format_us(sample.elapsed_us)
                    )
                };
                if sample.event_id.is_some() {
                    let id = ActionId(
                        u32::try_from(data.groups.len() + membership)
                            .expect("bounded contributor action count"),
                    );
                    lines.push(action_line(label, id));
                } else {
                    lines.push(StyledLine {
                        text: label,
                        faces: Vec::new(),
                        actions: Vec::new(),
                    });
                }
            }
            node.body.push(OrgBlock::StyledLiteral(lines));
            let mut projection = write_document("", [node], 4096, Spacing::Blank);
            super::interaction_statistics::shade_duration_units(&mut projection);
            return Ok(ActionDocument {
                label: "*interaction-contributors*".into(),
                projection,
            });
        }
        let membership = index
            .checked_sub(data.groups.len())
            .ok_or("Unknown frozen action")?;
        let sample = data
            .members
            .get(membership)
            .and_then(|index| data.frozen.samples.get(*index))
            .copied()
            .ok_or("Unknown frozen contributor")?;
        let event = sample
            .event_id
            .ok_or("EventId unavailable for this sample")?;
        let mut node = super::interaction_details::event_report(
            &data.frozen.trace,
            sample,
            &data.frozen.catalog,
            permit,
        )?;
        let group_index = data
            .groups
            .partition_point(|group| group.members.end <= membership);
        if let Some(group) = data
            .groups
            .get(group_index)
            .filter(|group| group.members.len() > 1)
        {
            node.body.insert(
                0,
                OrgBlock::StyledLiteral(vec![action_line(
                    format!("← {} contributors", group.members.len()),
                    ActionId(group_index as u32),
                )]),
            );
        }
        permit.check()?;
        let mut projection = write_document("", [node], 4096, Spacing::Blank);
        super::interaction_statistics::shade_duration_units(&mut projection);
        Ok(ActionDocument {
            label: format!("*interaction-E{}*", event.0),
            projection,
        })
    }
}

#[cfg(test)]
mod tests;
