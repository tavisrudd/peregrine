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
struct Preparation(Action);
impl TargetPreparation for Preparation {
    fn identity(&self) -> PreparationIdentity {
        // The request retains this immutable producer. Its allocation cannot
        // be reused while any prepared target with this identity survives.
        PreparationIdentity {
            producer: crate::command_name::Name::core("inspect-action"),
            revision: Arc::as_ptr(&self.0.provider) as *const () as usize as u64,
            options: u64::from(self.0.id.0),
        }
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
        let app = App::from_document(
            &document,
            std::path::Path::new(&content.label),
            request.width,
            request.height,
        );
        permit.check()?;
        Ok(Buffer::Document(Box::new(DocumentBuffer::new(
            app, document,
        ))))
    }
}
impl App {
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
