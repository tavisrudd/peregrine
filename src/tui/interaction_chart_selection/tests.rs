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
        catalog: crate::test_fixtures::catalog(),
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
        assert!(
            provider
                .related_actions(ActionId(u32::MAX), permit)
                .is_err()
        );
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
        catalog: crate::test_fixtures::catalog(),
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
        catalog: crate::test_fixtures::catalog(),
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
        let document = crate::document::OutlineDocument::from_projection(
            &crate::mode::INSPECTION_MODE,
            projection,
        )?;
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
        catalog: crate::test_fixtures::catalog(),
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
        catalog: crate::test_fixtures::catalog(),
    });
    let mut builder = Builder::new(frozen);
    let group = builder.group("Mouse group".into(), [0, 1]).unwrap();
    let provider = builder.finish();
    crate::worker::WorkerJob::spawn("Mouse contributor test", move |permit| {
        let document = provider.prepare(group, permit)?;
        assert!(
            document
                .projection
                .text
                .contains("#17 · C-<wheel-down> · directory row ·")
        );
        assert!(
            document
                .projection
                .text
                .contains("#18 · mouse gesture unavailable · target unavailable ·")
        );
        let target = provider.prepare(document.projection.actions.spans[0].id, permit)?;
        assert_eq!(target.label, "*interaction-E18*");
        Ok(())
    })
    .wait_result()
    .unwrap();
}
