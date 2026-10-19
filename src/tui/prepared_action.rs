//! One named inspection behavior over immutable producer action facts.
use super::{
    navigation::{Buffer, DocumentBuffer},
    preview::{Landing, PreparationIdentity, Request, Target, TargetPreparation},
    App,
};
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
    face: super::faces::FaceId,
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
        let document = crate::mode::inspection_document(content.projection)?;
        let mut app = App::from_document(
            &document,
            std::path::Path::new(&content.label),
            request.width,
            request.height,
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
                                super::faces::LINK_HOVER
                            }
                            crate::document::actions::SelectionAppearance::Foreground => {
                                super::faces::STATS_DISTRIBUTION_SELECTED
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
    pub(super) fn prepared_button(&self, byte: usize) -> Option<super::keymap::Command> {
        let action = self.prepared_action(byte)?;
        let name = action.provider.button(action.id)?;
        super::keymap::Command::named().find(|command| {
            command
                .identity()
                .render(crate::command_name::NameDisplay::Qualified)
                == name
        })
    }

    pub(super) fn prepared_button_at_point(&self) -> Option<super::keymap::Command> {
        self.prepared_button(self.exact_point()?.byte())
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
mod tests {
    use super::*;
    use crate::document::{
        actions::{ActionDocument, PreparedActions, SourceAction},
        Projection,
    };
    struct Nested;
    impl ActionProvider for Nested {
        fn prepare(
            &self,
            _action: ActionId,
            permit: &WorkerPermit,
        ) -> Result<ActionDocument, String> {
            permit.check()?;
            Ok(ActionDocument {
                label: "nested authority".into(),
                projection: Projection::plain("child".into()),
            })
        }
    }
    struct Parent(Arc<dyn ActionProvider>);
    impl ActionProvider for Parent {
        fn prepare(
            &self,
            _action: ActionId,
            permit: &WorkerPermit,
        ) -> Result<ActionDocument, String> {
            permit.check()?;
            let mut projection = Projection::plain("child".into());
            projection.actions = PreparedActions {
                spans: vec![SourceAction {
                    hover: false,
                    start: 0,
                    end: 5,
                    id: ActionId(9),
                }],
                provider: Some(self.0.clone()),
            };
            Ok(ActionDocument {
                label: "parent".into(),
                projection,
            })
        }
    }
    struct List;
    impl ActionProvider for List {
        fn prepare(
            &self,
            _action: ActionId,
            permit: &WorkerPermit,
        ) -> Result<ActionDocument, String> {
            permit.check()?;
            let mut node = crate::org_node::OrgNode::new(None, "Contributor list");
            node.body.push(crate::org_node::OrgBlock::Paragraph(vec![
                "Select an event.".into(),
            ]));
            node.body.push(crate::org_node::OrgBlock::StyledLiteral(
                (0..12)
                    .map(|index| crate::org_node::StyledLine {
                        text: format!("E{index} contributor"),
                        faces: Vec::new(),
                        actions: vec![SourceAction {
                            hover: true,
                            start: 0,
                            end: 2,
                            id: ActionId(index),
                        }],
                    })
                    .collect(),
            ));
            Ok(ActionDocument {
                label: "*contributors*".into(),
                projection: crate::org_node::write_document(
                    "",
                    [node],
                    512,
                    crate::org_node::Spacing::Blank,
                ),
            })
        }
    }
    struct Linked;
    impl ActionProvider for Linked {
        fn prepare(&self, _: ActionId, _: &WorkerPermit) -> Result<ActionDocument, String> {
            Ok(ActionDocument {
                label: "*linked-detail*".into(),
                projection: Projection::plain("Details".into()),
            })
        }
        fn related_actions(&self, _: ActionId, _: &WorkerPermit) -> Result<Vec<ActionId>, String> {
            Ok(vec![ActionId(0), ActionId(2)])
        }
    }
    struct Automatic;
    impl ActionProvider for Automatic {
        fn preview_on_point(&self, action: ActionId) -> bool {
            action.0 < 2
        }
        fn prepare(
            &self,
            action: ActionId,
            permit: &WorkerPermit,
        ) -> Result<ActionDocument, String> {
            permit.check()?;
            Ok(ActionDocument {
                label: format!("*point-{}*", action.0),
                projection: Projection::plain("Details".into()),
            })
        }
    }
    fn automatic_host(width: usize) -> App {
        let mut projection = crate::org_node::write_blocks(
            &[crate::org_node::OrgBlock::StyledLiteral(vec![
                crate::org_node::StyledLine {
                    text: " aaa bbb ccc".into(),
                    faces: Vec::new(),
                    actions: (0..3)
                        .map(|id| SourceAction {
                            start: 1 + id * 4,
                            end: 4 + id * 4,
                            id: ActionId(id as u32),
                            hover: false,
                        })
                        .collect(),
                },
            ])],
            100,
        );
        projection.actions.provider = Some(Arc::new(Automatic));
        let document = crate::mode::inspection_document(projection).unwrap();
        App::from_document(
            &document,
            std::path::Path::new("*automatic-host*"),
            width,
            30,
        )
    }
    fn point_at_action(host: &mut App, id: u32, offset: usize) {
        let row = (0..host.view.row_count())
            .find(|row| {
                host.view
                    .row_actions(*row)
                    .iter()
                    .any(|action| action.id == ActionId(id))
            })
            .unwrap();
        let start = host
            .view
            .row_actions(row)
            .iter()
            .find(|action| action.id == ActionId(id))
            .unwrap()
            .start;
        host.cursor = row;
        host.set_prepared_point_from_row_byte(row, start + offset);
        assert!(host.exact_point().is_some());
    }
    #[test]
    fn automatic_action_preview_reuses_targets_preserves_dismissal_and_obeys_frame_policy() {
        let mut host = automatic_host(100);
        point_at_action(&mut host, 0, 0);
        assert!(
            !host.follow_action_point(false, false),
            "phone remains click driven"
        );
        assert!(
            !host.follow_action_point(true, true),
            "covered host does not open details"
        );
        assert!(host.link_preview.is_none());
        assert!(host.follow_action_point(false, true));
        let point = host.exact_point().cloned();
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                assert!(!host.follow_action_point(false, true));
            }
        });
        assert_eq!(allocations, 0);
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for offset in [1, 0, 1, 0] {
                point_at_action(&mut host, 0, offset);
                assert!(
                    !host.follow_action_point(false, true),
                    "same group keeps current request"
                );
            }
        });
        assert_eq!(allocations, 0);
        point_at_action(&mut host, 1, 0);
        assert!(host.follow_action_point(false, true));
        assert!(host.close_explicit_preview());
        assert!(!host.follow_action_point(false, true));
        assert!(host.link_preview.is_none());
        point_at_action(&mut host, 2, 0);
        assert!(
            !host.follow_action_point(false, true),
            "contributor link does not opt in"
        );
        assert!(
            host.inspect_action_at_point(),
            "explicit activation still works"
        );
        assert!(
            !host.follow_action_point(false, true),
            "manual choice is not overwritten"
        );
        assert!(host.close_explicit_preview());
        point_at_action(&mut host, 0, 0);
        assert_eq!(host.exact_point(), point.as_ref());
        assert!(host.follow_action_point(false, true));
    }
    #[test]
    fn dismissed_point_preview_survives_same_document_adoption_without_reopening() {
        crate::worker::WorkerJob::spawn("Point preview adoption", |_| {
            let mut host = automatic_host(100);
            point_at_action(&mut host, 0, 0);
            assert!(host.follow_action_point(false, true));
            assert!(host.close_explicit_preview());
            let saved = host.action_preview_point.clone();
            for width in [54, 100] {
                let mut stage = App::from_document_with_runtime(
                    host.buffer.prepared_document(),
                    std::path::Path::new("*automatic-host*"),
                    width,
                    30,
                    host.buffer.runtime().clone(),
                );
                stage.theme_generation = host.theme_generation.wrapping_add(1);
                host.adopt_stage(stage);
                assert_eq!(host.action_preview_point, saved);
                assert!(!host.follow_action_point(false, true));
                assert!(host.link_preview.is_none());
            }
            host.adopt_stage(automatic_host(100));
            assert!(host.action_preview_point.is_none());
            point_at_action(&mut host, 0, 0);
            assert!(
                host.follow_action_point(false, true),
                "new snapshot has new authority"
            );
            Ok(())
        })
        .wait_result()
        .unwrap();
    }

    #[test]
    fn ready_inspection_highlights_cached_unicode_action_ranges_and_close_clears_them() {
        use crate::org_node::{OrgBlock, StyledLine};
        for width in [54, 100] {
            let provider: Arc<dyn ActionProvider> = Arc::new(Linked);
            let mut projection = crate::org_node::write_blocks(
                &[OrgBlock::StyledLiteral(vec![StyledLine {
                    text: "A界⠿B".into(),
                    faces: Vec::new(),
                    actions: vec![
                        SourceAction {
                            start: 0,
                            end: 1,
                            id: ActionId(0),
                            hover: false,
                        },
                        SourceAction {
                            start: 1,
                            end: 4,
                            id: ActionId(1),
                            hover: false,
                        },
                        SourceAction {
                            start: 4,
                            end: 7,
                            id: ActionId(2),
                            hover: false,
                        },
                    ],
                }])],
                100,
            );
            projection.actions.provider = Some(provider.clone());
            let document = crate::mode::inspection_document(projection).unwrap();
            let mut host =
                App::from_document(&document, std::path::Path::new("*charts*"), width, 30);
            host.show_prepared_action(Action {
                provider,
                id: ActionId(0),
            });
            host.poll_link_preview(false, std::time::Duration::ZERO);
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while host.link_preview_waiting() {
                assert!(std::time::Instant::now() < deadline);
                host.poll_link_preview(false, std::time::Duration::ZERO);
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            let row = (0..host.view.row_count())
                .find(|row| !host.view.row_actions(*row).is_empty())
                .unwrap();
            let actions = host.view.row_actions(row).to_vec();
            assert_eq!(actions.len(), 3);
            assert_eq!(actions[1].end - actions[1].start, 2);
            assert!(host.view.action_hover_at(row, actions[0].start).is_none());
            let mut canvas = super::super::canvas::Canvas::new(width, 30);
            host.draw(&mut canvas).unwrap();
            let layout = host.frame_layout();
            let y = row - layout.content_top(host.top);
            let colors = {
                let region = canvas.region(layout.rects.body);
                actions
                    .iter()
                    .map(|action| region.row(y)[action.start].bg)
                    .collect::<Vec<_>>()
            };
            assert_ne!(colors[0], colors[1]);
            assert_eq!(colors[0], colors[2]);
            // The newly added paint loop only reads cached spans and performs
            // exact-ID membership; the full draw's legacy allocations are
            // covered by its existing regression ceilings.
            let selection = host
                .link_preview
                .as_ref()
                .unwrap()
                .action_selection()
                .unwrap();
            let provider = host
                .buffer
                .prepared_document()
                .actions()
                .provider
                .as_ref()
                .unwrap();
            assert!(selection.matches(provider));
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                for _ in 0..100 {
                    let mut region = canvas.region(layout.rects.body);
                    selection.paint(host.view.row_actions(row), &mut region, y);
                }
            });
            assert_eq!(allocations, 0);
            assert!(host.close_explicit_preview());
            host.draw(&mut canvas).unwrap();
            let layout = host.frame_layout();
            let y = row - layout.content_top(host.top);
            let region = canvas.region(layout.rects.body);
            assert_eq!(
                region.row(y)[actions[0].start].bg,
                region.row(y)[actions[2].start].bg
            );
            assert_ne!(region.row(y)[actions[0].start].bg, colors[0]);
        }
    }

    #[test]
    fn selection_survives_same_snapshot_reflow_and_theme_but_not_replacement() {
        crate::worker::WorkerJob::spawn("Inspection reflow test", move |permit| {
            let provider: Arc<dyn ActionProvider> = Arc::new(Linked);
            let action = Action {
                provider: provider.clone(),
                id: ActionId(0),
            };
            let request = Request {
                target: action.target(),
                width: 100,
                height: 30,
                picker: super::super::buffer::PickerRows {
                    rows: 0,
                    contents_only: true,
                    current_line: false,
                },
            };
            let Buffer::Document(mut detail) = Preparation(action).prepare(permit, &request)?
            else {
                panic!("document inspection");
            };
            let path = std::path::Path::new("*linked-detail*");
            for width in [54, 100, 54] {
                let mut stage = App::from_document_with_runtime(
                    detail.app.buffer.prepared_document(),
                    path,
                    width,
                    30,
                    detail.app.buffer.runtime().clone(),
                );
                stage.theme_generation = detail.app.theme_generation.wrapping_add(1);
                detail.app.adopt_stage(stage);
                assert!(detail
                    .app
                    .action_selection
                    .as_ref()
                    .unwrap()
                    .contains(&provider, ActionId(2)));
            }
            let replacement = App::new("* Replacement\n", path, 100, 30);
            detail.app.adopt_stage(replacement);
            assert!(detail.app.action_selection.is_none());
            Ok(())
        })
        .wait_result()
        .unwrap();
    }

    #[test]
    fn selected_histograms_change_only_foreground_and_timeline_keeps_event_color() {
        use super::super::{canvas::Canvas, faces};
        let selection = Selection {
            provider: Arc::new(List),
            actions: vec![
                SelectedAction {
                    id: ActionId(0),
                    face: faces::STATS_DISTRIBUTION_SELECTED,
                },
                SelectedAction {
                    id: ActionId(1),
                    face: faces::LINK_HOVER,
                },
            ],
        };
        let actions = [0, 1, 2].map(|index| crate::render::RowAction {
            start: index,
            end: index + 1,
            id: ActionId(index as u32),
            hover: false,
        });
        let mut canvas = Canvas::new(10, 1);
        canvas.text_mapped(
            0,
            0,
            "\x1b[38;2;140;140;140m█\x1b[38;2;109;190;119m⠿\x1b[38;2;140;140;140m█",
            10,
        );
        let before = canvas.row(0)[..3].to_vec();
        let rect = super::super::canvas::Rect {
            x: 0,
            y: 0,
            width: 10,
            height: 1,
        };
        selection.paint(&actions, &mut canvas.region(rect), 0);
        assert_eq!(
            canvas.palette.rgb_of(canvas.row(0)[0].fg),
            faces::STATS_DISTRIBUTION_SELECTED.fg
        );
        assert_eq!(canvas.row(0)[0].bg, before[0].bg);
        assert_eq!(canvas.row(0)[1].fg, before[1].fg);
        assert_ne!(canvas.row(0)[1].bg, before[1].bg);
        assert_eq!(canvas.row(0)[2], before[2]);
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                selection.paint(&actions, &mut canvas.region(rect), 0);
            }
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    fn selection_membership_requires_same_producer_and_allocates_nothing() {
        let provider: Arc<dyn ActionProvider> = Arc::new(List);
        let other: Arc<dyn ActionProvider> = Arc::new(List);
        let selection = Selection {
            provider: provider.clone(),
            actions: [ActionId(1), ActionId(7)]
                .into_iter()
                .map(|id| SelectedAction {
                    id,
                    face: super::super::faces::LINK_HOVER,
                })
                .collect(),
        };
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                assert!(selection.contains(&provider, ActionId(7)));
                assert!(!selection.contains(&provider, ActionId(2)));
                assert!(!selection.contains(&other, ActionId(7)));
            }
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    fn companion_paints_prepared_literal_contributor_rows() {
        for width in [54, 100, 200] {
            let mut host = App::new(
                "* Host\nROOT HOST TEXT\n",
                std::path::Path::new("host.org"),
                width,
                30,
            );
            host.show_prepared_action(Action {
                provider: Arc::new(List),
                id: ActionId(0),
            });
            host.poll_link_preview(false, std::time::Duration::ZERO);
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while host.link_preview_waiting() {
                assert!(std::time::Instant::now() < deadline, "inspection pending");
                host.poll_link_preview(false, std::time::Duration::ZERO);
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            let mut canvas = super::super::canvas::Canvas::new(width, 30);
            host.draw(&mut canvas).unwrap();
            let rows = (0..30)
                .map(|row| canvas.row_text(row))
                .collect::<Vec<_>>()
                .join("\n");
            assert!(rows.contains("E0 contributor"), "{rows}");
        }
    }
    #[test]
    fn auxiliary_action_hover_requires_accepted_serial_and_allocates_nothing_when_unchanged() {
        use super::super::{
            navigation::Navigation,
            preview::{AuxiliaryPreview, PreviewOptions},
        };
        use crossterm::event::{KeyModifiers, MouseEvent, MouseEventKind};
        let path = std::path::Path::new("hover-host.org");
        let nav = Navigation::new(
            App::new("* Host\n", path, 100, 30),
            None,
            false,
            path.into(),
        );
        let owner = nav
            .displayed_identity
            .as_ref()
            .unwrap()
            .runtime()
            .unwrap()
            .buffer;
        let mut preview = AuxiliaryPreview::new(PreviewOptions::LINK_COMPANION);
        let allocation =
            super::super::window::AuxiliaryAllocation::inset(super::super::canvas::Rect {
                x: 4,
                y: 10,
                width: 90,
                height: 18,
            });
        preview.select_in(
            Action {
                provider: Arc::new(List),
                id: ActionId(0),
            }
            .target(),
            allocation,
        );
        preview.settle_for_test();
        let layout = allocation.layout(nav.app.frame_layout());
        let mut canvas = super::super::canvas::Canvas::new(100, 30);
        preview.draw_in(&mut canvas, layout).unwrap();
        let (row, column) = (0..30)
            .find_map(|row| {
                canvas
                    .row_text(row)
                    .find("E0 contributor")
                    .map(|column| (row, column))
            })
            .unwrap();
        let mouse = MouseEvent {
            kind: MouseEventKind::Moved,
            row: row as u16,
            column: column as u16,
            modifiers: KeyModifiers::NONE,
        };
        assert!(!preview.hover(mouse, Some(1)));
        preview.stage_paint(owner, layout);
        preview.commit_paint(Some(1));
        assert!(!preview.hover(mouse, Some(2)));
        assert!(preview.hover(mouse, Some(1)));
        let (changed, allocations) =
            crate::alloc_count::count_allocations(|| preview.hover(mouse, Some(1)));
        assert!(!changed);
        assert_eq!(allocations, 0);
        preview.draw_in(&mut canvas, layout).unwrap();
        assert!(preview.hover(
            MouseEvent {
                column: (column + 3) as u16,
                ..mouse
            },
            Some(1)
        ));
        assert!(!preview.hover(
            MouseEvent {
                column: (column + 3) as u16,
                ..mouse
            },
            Some(1)
        ));
        assert!(preview.hover(mouse, Some(1)));
        assert!(preview.hover(
            MouseEvent {
                row: 0,
                column: 0,
                ..mouse
            },
            Some(1)
        ));
        assert!(!preview.hover(
            MouseEvent {
                row: 0,
                column: 0,
                ..mouse
            },
            Some(1)
        ));
    }

    #[test]
    fn accepted_inspection_uses_its_loaded_identity_instead_of_the_cache_key() {
        use super::super::navigation::{IntoOwnedBuffer, Navigation};
        let (key, owned) = crate::worker::WorkerJob::spawn("Inspection handoff", move |permit| {
            let action = Action {
                provider: Arc::new(Nested),
                id: ActionId(1534),
            };
            let request = Request {
                target: action.target(),
                width: 100,
                height: 20,
                picker: super::super::buffer::PickerRows {
                    rows: 0,
                    contents_only: true,
                    current_line: false,
                },
            };
            let preparation = Preparation(action);
            let buffer = preparation.prepare(permit, &request)?;
            let physical = buffer.resource_key();
            assert_ne!(physical, request.target.key);
            let loaded = preparation.loaded_key(&request, &buffer);
            assert_eq!(loaded, physical);
            Ok((physical, buffer.into_owned(&loaded)))
        })
        .wait_result()
        .unwrap();
        let path = std::path::Path::new("inspection-host.org");
        let app = App::new("* Host\nOriginal buffer\n", path, 100, 30);
        let mut nav = Navigation::new(app, None, false, path.into());
        assert!(nav.accept_picked(key.clone(), owned));
        assert_eq!(nav.key(), key);
        assert!(nav.app.source.contains("child"));
    }

    #[test]
    fn auxiliary_inspection_acceptance_preserves_the_registered_loaded_key() {
        use super::super::{
            navigation::Navigation,
            preview::{AuxiliaryPreview, PreviewOptions},
        };
        let action = Action {
            provider: Arc::new(Nested),
            id: ActionId(1534),
        };
        let target = action.target();
        let mut preview = AuxiliaryPreview::new(PreviewOptions::LINK_COMPANION);
        preview.set_frame_interval(std::time::Duration::ZERO);
        preview.select(target.clone(), 100, 20);
        preview.settle_for_test();
        assert!(preview.ready_for(&target));
        let (key, buffer) = preview.accept(100, 30).expect("ready inspection");
        assert_eq!(key, buffer.payload().resource_key());
        assert_ne!(key, target.key);
        let path = std::path::Path::new("inspection-host.org");
        let app = App::new("* Host\nOriginal buffer\n", path, 100, 30);
        let mut nav = Navigation::new(app, None, false, path.into());
        assert!(nav.accept_picked(key.clone(), buffer));
        assert_eq!(nav.key(), key);
    }

    #[test]
    fn nested_explicit_action_provider_keeps_its_authority() {
        let nested: Arc<dyn ActionProvider> = Arc::new(Nested);
        let parent: Arc<dyn ActionProvider> = Arc::new(Parent(nested.clone()));
        crate::worker::WorkerJob::spawn("Inspection test", move |permit| {
            let action = Action {
                provider: parent,
                id: ActionId(0),
            };
            let target = action.target();
            let request = Request {
                target,
                width: 54,
                height: 15,
                picker: super::super::buffer::PickerRows {
                    rows: 0,
                    contents_only: true,
                    current_line: false,
                },
            };
            let buffer = Preparation(action).prepare(permit, &request)?;
            let Buffer::Document(document) = buffer else {
                panic!("prepared document");
            };
            let action = document.app.prepared_action(0).unwrap();
            assert!(Arc::ptr_eq(&action.provider, &nested));
            assert_eq!(
                action.provider.prepare(action.id, permit)?.label,
                "nested authority"
            );
            Ok(())
        })
        .wait_result()
        .unwrap();
    }
}
