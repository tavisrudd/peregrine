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
        let mut node =
            super::interaction_details::event_report(&data.frozen.trace, sample, permit)?;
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
mod tests {
    use super::super::interaction_statistics::Kind;
    use super::*;
    use crate::event_trace::EventId;
    #[test]
    fn linked_membership_uses_exact_events_and_narrows_from_group_to_contributor() {
        let samples = (0..4)
            .map(|index| RecentEvent {
                event_id: Some(EventId(10 + index)),
                ordinal: index,
                kind: Kind::Key,
                outcome: Outcome::Presented,
                elapsed_us: 100 + index,
                memory_kib: 0,
                memory_age_ms: 0,
                presentation: None,
            })
            .collect();
        let mut builder = Builder::new(Arc::new(FrozenDetails {
            trace: VecDeque::new(),
            samples,
        }));
        let bin = builder
            .styled_group(
                "Bin".into(),
                [0, 1],
                crate::document::actions::SelectionAppearance::Foreground,
            )
            .unwrap();
        let point0 = builder.group("Point 0".into(), [0]).unwrap();
        let point1 = builder.group("Point 1".into(), [1]).unwrap();
        let other = builder.group("Other".into(), [2, 3]).unwrap();
        let crossing = builder.group("Other chart".into(), [1, 2]).unwrap();
        let provider = builder.finish();
        crate::worker::WorkerJob::spawn("Linked selection test", move |permit| {
            assert_eq!(
                provider.selection_appearance(bin, permit),
                crate::document::actions::SelectionAppearance::Foreground
            );
            assert_eq!(
                provider.selection_appearance(point0, permit),
                crate::document::actions::SelectionAppearance::Background
            );
            assert_eq!(
                provider.related_actions(bin, permit)?,
                vec![bin, point0, point1, crossing]
            );
            assert_eq!(provider.related_actions(point0, permit)?, vec![bin, point0]);
            assert_eq!(
                provider.related_actions(other, permit)?,
                vec![other, crossing]
            );
            let list = provider.prepare(bin, permit)?;
            let first = list.projection.actions.spans[0].id;
            assert_eq!(
                provider.related_actions(first, permit)?,
                vec![bin, point1, crossing]
            );
            assert!(provider
                .related_actions(ActionId(u32::MAX), permit)
                .is_err());
            Ok(())
        })
        .wait_result()
        .unwrap();
    }

    #[test]
    fn singleton_details_have_no_self_link_but_multiple_contributors_keep_their_back_action() {
        let frozen = Arc::new(FrozenDetails {
            trace: VecDeque::new(),
            samples: [EventId(31), EventId(99)]
                .into_iter()
                .enumerate()
                .map(|(index, id)| RecentEvent {
                    event_id: Some(id),
                    ordinal: index as u64,
                    kind: Kind::Key,
                    outcome: Outcome::Presented,
                    elapsed_us: 100 + index as u64,
                    memory_kib: 0,
                    memory_age_ms: 0,
                    presentation: None,
                })
                .collect(),
        });
        let mut builder = Builder::new(frozen);
        let singleton = builder.group("One".into(), [0]).unwrap();
        let multiple = builder.group("Several".into(), [0, 1]).unwrap();
        let provider = builder.finish();
        crate::worker::WorkerJob::spawn("Inspect navigation test", move |permit| {
            let single = provider.prepare(singleton, permit)?;
            assert_eq!(single.label, "*interaction-E31*");
            assert!(!single.projection.text.contains("←"));
            assert!(single.projection.actions.spans.is_empty());
            let list = provider.prepare(multiple, permit)?;
            assert_eq!(list.projection.actions.spans.len(), 2);
            let event_action = list.projection.actions.spans[0].id;
            let detail = provider.prepare(event_action, permit)?;
            assert_eq!(detail.label, "*interaction-E99*");
            assert!(detail.projection.text.contains("← 2 contributors"));
            assert_eq!(detail.projection.actions.spans.len(), 1);
            assert_eq!(detail.projection.actions.spans[0].id, multiple);
            for document in [&single, &list, &detail] {
                let start = document.projection.find("µs").expect("duration unit");
                assert!(
                    document.projection.appearance.iter().any(|span| {
                        span.start <= start
                            && span.end >= start + "µs".len()
                            && span.face == super::super::faces::STATS_TABLE_MICROSECONDS
                    }),
                    "unshaded duration in {}",
                    document.label
                );
                crate::document::validate_appearance(
                    &document.projection,
                    &document.projection.appearance,
                )
                .unwrap();
            }

            let back = provider.prepare(detail.projection.actions.spans[0].id, permit)?;
            assert_eq!(back.label, list.label);
            assert_eq!(back.projection.text, list.projection.text);
            Ok(())
        })
        .wait_result()
        .unwrap();
    }

    #[test]
    fn frozen_membership_is_exact_slowest_first_even_without_trace_records() {
        let samples = [(31, 100), (99, 900), (7, 100)]
            .into_iter()
            .enumerate()
            .map(|(i, (id, elapsed_us))| RecentEvent {
                event_id: Some(EventId(id)),
                ordinal: i as u64,
                kind: Kind::Key,
                outcome: Outcome::Presented,
                elapsed_us,
                memory_kib: 0,
                memory_age_ms: 0,
                presentation: None,
            })
            .collect();
        let frozen = Arc::new(FrozenDetails {
            trace: VecDeque::new(),
            samples,
        });
        let mut builder = Builder::new(frozen);
        let id = builder.group("Exact bin".into(), [2, 0, 1]).unwrap();
        assert_eq!(builder.data.members, vec![1, 0, 2]);
        let provider = builder.finish();
        let result = crate::worker::WorkerJob::spawn("Inspect test", move |permit| {
            let list = provider.prepare(id, permit)?;
            let text = list.projection.text.as_ref();
            assert!(text.find("#1 ·").unwrap() < text.find("#0 ·").unwrap());
            assert!(text.find("#0 ·").unwrap() < text.find("#2 ·").unwrap());
            let mut projection = list.projection.clone();
            projection.actions.provider = Some(provider.clone());
            let document = crate::mode::inspection_document(projection)?;
            let mut app = super::super::App::from_document(
                &document,
                std::path::Path::new("*inspection-test*"),
                96,
                12,
            );
            let rows = (0..app.view.row_count())
                .map(|row| app.view.row(row))
                .collect::<Vec<_>>()
                .join("\n");
            assert!(rows.contains("#1 ·"), "prepared inspection rows: {rows:?}");
            let mut canvas = super::super::canvas::Canvas::new(100, 30);
            for row in 0..30 {
                canvas.text(row, 0, "RETAINED HOST", 100);
            }
            let allocation =
                super::super::window::AuxiliaryAllocation::inset(super::super::canvas::Rect {
                    x: 0,
                    y: 15,
                    width: 100,
                    height: 13,
                });
            let layout = allocation.layout(app.frame_layout());
            app.draw_in(&mut canvas, layout).unwrap();
            let painted = (15..28)
                .map(|row| canvas.row_text(row))
                .collect::<Vec<_>>()
                .join("\n");
            assert!(
                painted.contains("#1"),
                "painted inspection rows: {painted:?}; render {rows:?}"
            );

            let event = list.projection.actions.spans[0].id;
            let detail = provider.prepare(event, permit)?;
            assert!(detail.label.contains("E99"));
            assert!(!detail.projection.text.contains("E31"));
            Ok(())
        });
        result.wait_result().unwrap();
    }
    #[test]
    fn contributor_labels_join_mode_and_key_by_exact_event_without_changing_actions() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let frozen = Arc::new(FrozenDetails {
            trace: VecDeque::from([
                Record::InputKey {
                    id: EventId(31),
                    key: KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL),
                },
                Record::OwnerMode {
                    id: EventId(31),
                    mode: crate::command_name::Name::core("org-mode"),
                },
                Record::Keymap {
                    id: EventId(31),
                    kind: "global",
                    mode: None,
                    sequence_len: 2,
                },
                Record::KeySequence {
                    id: EventId(31),
                    offset: 0,
                    len: 2,
                    total: 2,
                    keys: [
                        KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL),
                        KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL),
                        KeyEvent::new(KeyCode::Null, KeyModifiers::NONE),
                        KeyEvent::new(KeyCode::Null, KeyModifiers::NONE),
                    ],
                },
            ]),
            samples: [31, 99]
                .into_iter()
                .map(|id| RecentEvent {
                    event_id: Some(EventId(id)),
                    ordinal: id,
                    kind: Kind::Key,
                    outcome: Outcome::Presented,
                    elapsed_us: id,
                    memory_kib: 0,
                    memory_age_ms: 0,
                    presentation: None,
                })
                .collect(),
        });
        let mut builder = Builder::new(frozen);
        let group = builder.group("Both".into(), [0, 1]).unwrap();
        let provider = builder.finish();
        crate::worker::WorkerJob::spawn("Contributor context test", move |permit| {
            let document = provider.prepare(group, permit)?;
            let text = &document.projection.text;
            let known = text.lines().find(|line| line.contains("#31 ·")).unwrap();
            assert!(known.contains("#31 · C-x C-f · core/org-mode ·"));
            let missing = text.lines().find(|line| line.contains("#99 ·")).unwrap();
            assert!(missing.contains("#99 · key unavailable · mode unavailable ·"));
            let event = provider.prepare(document.projection.actions.spans[0].id, permit)?;
            assert_eq!(event.label, "*interaction-E99*");
            Ok(())
        })
        .wait_result()
        .unwrap();
    }
    #[test]
    fn mouse_contributors_show_gesture_and_accepted_region_without_cross_event_fallback() {
        use crossterm::event::{KeyModifiers, MouseEvent, MouseEventKind};
        let frozen = Arc::new(FrozenDetails {
            trace: VecDeque::from([
                Record::InputMouse {
                    id: EventId(17),
                    mouse: MouseEvent {
                        kind: MouseEventKind::ScrollDown,
                        modifiers: KeyModifiers::CONTROL,
                        column: 8,
                        row: 5,
                    },
                },
                Record::PointerTarget {
                    id: EventId(17),
                    frame: 1,
                    window: None,
                    serial: 2,
                    region: crate::event_trace::PointerRegion::DirectoryRow,
                    point_byte: None,
                    action: None,
                },
            ]),
            samples: [17, 18]
                .into_iter()
                .map(|id| RecentEvent {
                    event_id: Some(EventId(id)),
                    ordinal: id,
                    kind: Kind::Wheel,
                    outcome: Outcome::Presented,
                    elapsed_us: id,
                    memory_kib: 0,
                    memory_age_ms: 0,
                    presentation: None,
                })
                .collect(),
        });
        let mut builder = Builder::new(frozen);
        let group = builder.group("Mouse group".into(), [0, 1]).unwrap();
        let provider = builder.finish();
        crate::worker::WorkerJob::spawn("Mouse contributor test", move |permit| {
            let document = provider.prepare(group, permit)?;
            assert!(document
                .projection
                .text
                .contains("#17 · C-<wheel-down> · directory row ·"));
            assert!(document
                .projection
                .text
                .contains("#18 · mouse gesture unavailable · target unavailable ·"));
            let target = provider.prepare(document.projection.actions.spans[0].id, permit)?;
            assert_eq!(target.label, "*interaction-E18*");
            Ok(())
        })
        .wait_result()
        .unwrap();
    }
}
