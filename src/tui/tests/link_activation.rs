//! Member origin authority, Enter and click parity, and landing.

use super::support::{finish_classified_link_job, view_from_text};
use crate::document::literals::Literals;
use crate::navigation_target::{InitialTarget, JumpTarget};
use crate::position::Affinity;
use crate::position::Snapshot;
use crate::tui::buffer::SelectedView;
use crate::tui::{App, FileLink, SourceView, mark_state};
use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use pere_syntax::prog::FUNDAMENTAL_MODE;
use std::{path::Path, time::Duration};

#[test]
fn prepared_backlink_choices_land_on_bare_and_described_links_and_return_to_anchor() {
    use crate::document::OutlineDocument;
    use crate::document::mode::ORG_MODE;
    use crate::tui::{Navigation, ScreenSize, link_activation::activate_prepared_position};

    let source = "* Heading\norigin\nAnchor <<goal>> here\n[[goal]]\n[[goal][described link]]\n";
    let path = Path::new("backlinks.org");
    let document = OutlineDocument::from_source(&ORG_MODE, source, path);
    let anchor = source.find("<<goal>>").unwrap() + 2;
    let targets = [
        (source.find("[[goal]]").unwrap() + 2, 4),
        (source.find("[[goal][described link]]").unwrap() + 2, 5),
    ];
    for width in [100, 54] {
        for (target, line) in targets {
            let screen = ScreenSize { width, height: 24 };
            let app = App::from_document(&document, path, width, 24);
            let mut nav = Navigation::new(app, None, false, path.to_owned());
            let anchor_position = document.position(anchor, Affinity::Before).unwrap();
            activate_prepared_position(&mut nav, &anchor_position, screen).unwrap();
            assert_eq!(nav.app.current_mark().unwrap().source_line, 3);

            let epoch = nav.app.cursor_visibility.motion_epochs().0;
            let choice = document.position(target, Affinity::Before).unwrap();
            activate_prepared_position(&mut nav, &choice, screen).unwrap();
            assert_eq!(nav.app.current_mark().unwrap().source_line, line);
            assert!(nav.app.cursor_visibility.motion_epochs().0 > epoch);
            assert!(
                nav.app.exact_point().is_some(),
                "backlink needs a visible point"
            );
            if line == 4 {
                assert_eq!(nav.app.source_point().unwrap().byte(), target);
            }

            assert!(nav.app.pop_mark());
            assert_eq!(nav.app.current_mark().unwrap().source_line, 3);
        }
    }
}

#[test]
fn older_prepared_backlink_position_cannot_move_a_replaced_document() {
    use crate::document::OutlineDocument;
    use crate::document::mode::ORG_MODE;
    use crate::tui::{Navigation, ScreenSize, link_activation::activate_prepared_position};

    let path = Path::new("backlinks.org");
    let old_source = "* Heading\n<<goal>>\n[[goal]]\n";
    let old = OutlineDocument::from_source(&ORG_MODE, old_source, path);
    let position = old
        .position(old_source.find("[[goal]]").unwrap() + 2, Affinity::Before)
        .unwrap();
    let replacement =
        OutlineDocument::from_source(&ORG_MODE, "* Heading\n<<goal>>\nreplacement\n", path);
    let app = App::from_document(&replacement, path, 80, 24);
    let mut nav = Navigation::new(app, None, false, path.to_owned());
    let before = nav.app.current_mark();
    assert_eq!(
        activate_prepared_position(
            &mut nav,
            &position,
            ScreenSize {
                width: 80,
                height: 24
            },
        ),
        Err("Backlink belongs to an older document".to_owned())
    );
    assert_eq!(nav.app.current_mark(), before);
    assert!(nav.app.buffer.marks().is_empty());
}

#[test]
fn prepared_backlink_landing_from_a_section_uses_the_full_document_point() {
    use crate::document::OutlineDocument;
    use crate::document::mode::ORG_MODE;
    use crate::tui::{Navigation, ScreenSize, link_activation::activate_prepared_position};

    let source = "* Earlier\nearlier body\n* Target\n<<goal>>\n[[goal]]\n";
    let path = Path::new("section-backlinks.org");
    let document = OutlineDocument::from_source(&ORG_MODE, source, path);
    let start = source.find("* Target").unwrap();
    let app = App::from_document(&document, path, 54, 24).attached_view(
        54,
        24,
        Some(start..source.len()),
    );
    assert_eq!(app.source_byte_base, start);
    let mut nav = Navigation::new(app, None, false, path.to_owned());
    let target = source.find("[[goal]]").unwrap() + 2;
    let position = document.position(target, Affinity::Before).unwrap();
    activate_prepared_position(
        &mut nav,
        &position,
        ScreenSize {
            width: 54,
            height: 24,
        },
    )
    .unwrap();
    assert_eq!(nav.app.source_byte_base, 0);
    assert_eq!(nav.app.current_mark().unwrap().source_line, 5);
    assert_eq!(nav.app.source_point().unwrap().byte(), target);
}

#[test]
fn link_activation_uses_each_members_target_bytes_across_rows_and_sections() {
    use crate::document::{
        origins::{Mapping, Origins, Run},
        prepared_text::Projection,
    };
    use crate::tui::{
        LinkActivation, MessageLog, Navigation, Overlay, ScreenSize, activate_selected_link,
        org_enter_link,
    };
    let root = std::env::temp_dir().join(format!("pere-link-origins-{}", std::process::id()));
    for member in ["first", "second"] {
        std::fs::create_dir_all(root.join(member)).unwrap();
        std::fs::write(
            root.join(member).join("target.org"),
            format!("* {member} destination\n"),
        )
        .unwrap();
    }
    let host = root.join("host.org");
    for table in [false, true] {
        let first = "[[file:target.org][first member link]]";
        let second = "[[file:target.org][second member link]]";
        let prefix = "* Earlier\nearlier text\n\n* Joined\n";
        let body = if table {
            format!("| {first} | {second} |\n")
        } else {
            format!("{first}\n{second}\n")
        };
        let text = format!("{prefix}{body}");
        let ranges = [
            text.find(first).unwrap()..text.find(first).unwrap() + first.len(),
            text.find(second).unwrap()..text.find(second).unwrap() + second.len(),
        ];
        let runs = [first, second]
            .into_iter()
            .enumerate()
            .map(|(index, fragment)| Run {
                prepared: ranges[index].clone(),
                source: std::sync::Arc::new(Snapshot {
                    path: root
                        .join(if index == 0 { "first" } else { "second" })
                        .join("member.org"),
                    resource: crate::resource::ResourceData::new(
                        fragment.as_bytes().to_vec(),
                        None,
                    ),
                }),
                mapping: Mapping::Copied { start: 0 },
            })
            .collect::<Vec<_>>();
        let document = crate::document::OutlineDocument::from_projection(
            &crate::document::mode::ORG_MODE,
            Projection {
                anchors: Default::default(),
                appearance: Vec::new(),
                actions: Default::default(),
                text: std::borrow::Cow::Borrowed(&text),
                literals: Literals::default(),
                source_spans: Vec::new(),
                origins: Some(Origins::new(&text, runs.clone()).unwrap()),
            },
        )
        .unwrap();
        for width in [100, 54, 18] {
            if table && width == 18 {
                continue;
            } // Both table cells must be visible to click.
            for section in [false, true] {
                for member in [0, 1] {
                    let whole = App::from_document(&document, &host, width, 30);
                    let start = text.find("* Joined").unwrap();
                    let mut app = if section {
                        whole.attached_view(width, 30, Some(start..text.len()))
                    } else {
                        whole
                    };
                    let hits = app.link_hits();
                    let expected = ranges[member].start + 2;
                    let hit = hits
                        .iter()
                        .find(|hit| hit.prepared_offset == Some(expected))
                        .unwrap()
                        .clone();
                    if !table && width == 100 && member == 1 {
                        assert_eq!(
                            hits[0].row, hit.row,
                            "paragraph joins member links onto one row"
                        );
                    }
                    app.set_point_row(if member == 0 { hit.row } else { 0 }); // Mouse must ignore point's origin.
                    let mut nav = Navigation::new(app, None, false, host.clone());
                    let activation = if member == 0 {
                        org_enter_link(&nav.app).unwrap()
                    } else {
                        let body = nav.app.frame_layout().body_input(
                            crate::tui::window::MouseTarget::Window(nav.app.frame_layout().window),
                        );
                        let mouse = MouseEvent {
                            kind: MouseEventKind::Down(MouseButton::Left),
                            column: hit.start as u16,
                            row: nav.app.screen_row(hit.row) as u16,
                            modifiers: KeyModifiers::NONE,
                        };
                        let selected = nav.app.link_hit_at_in(mouse, body).unwrap();
                        LinkActivation {
                            link: selected.target,
                            prepared_offset: selected.prepared_offset,
                            external: false,
                            pointer: Some((mouse, body)),
                        }
                    };
                    assert_eq!(activation.prepared_offset, Some(expected));
                    let mut messages = MessageLog::default();
                    let mut overlay = Overlay::None;
                    let job = activate_selected_link(
                        &mut nav,
                        &document,
                        activation,
                        &mut messages,
                        &mut overlay,
                        ScreenSize { width, height: 30 },
                    )
                    .unwrap();
                    let expected_path = root
                        .join(if member == 0 { "first" } else { "second" })
                        .join("target.org");
                    let opened = finish_classified_link_job(
                        &mut nav,
                        &mut messages,
                        &mut overlay,
                        job,
                        ScreenSize { width, height: 30 },
                    )
                    .unwrap();
                    let crate::tui::navigation::Opened::Document(opened) = opened else {
                        panic!("document target")
                    };
                    nav.finish_visit_document(crate::tui::navigation::Return::History, *opened);
                    assert_eq!(nav.current_path, expected_path);
                }
            }
        }
        // A valid rendered target in a mapping gap remains unknown; it must
        // not borrow the first member's source merely because it shares a row.
        let gap = crate::document::OutlineDocument::from_projection(
            &crate::document::mode::ORG_MODE,
            Projection {
                anchors: Default::default(),
                appearance: Vec::new(),
                actions: Default::default(),
                text: std::borrow::Cow::Borrowed(&text),
                literals: Literals::default(),
                source_spans: Vec::new(),
                origins: Some(Origins::new(&text, vec![runs[0].clone()]).unwrap()),
            },
        )
        .unwrap();
        let app = App::from_document(&gap, &host, 100, 30);
        let hit = app
            .link_hits()
            .into_iter()
            .find(|hit| hit.prepared_offset == Some(ranges[1].start + 2))
            .unwrap();
        let mut nav = Navigation::new(app, None, false, host.clone());
        assert!(
            activate_selected_link(
                &mut nav,
                &gap,
                LinkActivation {
                    link: hit.target,
                    prepared_offset: hit.prepared_offset,
                    external: false,
                    pointer: None
                },
                &mut MessageLog::default(),
                &mut Overlay::None,
                ScreenSize {
                    width: 100,
                    height: 30
                }
            )
            .is_none()
        );
        assert!(nav.app.echo_message.is_some());
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn org_enter_and_click_share_destination_marks_and_landing() {
    use crate::tui::{
        LinkActivation, MessageLog, Navigation, Overlay, ScreenSize, activate_selected_link,
        run_org_enter,
    };
    let source = "* Origin\n[[* First][first link]] and [[* Second][second link]]\n* First\nFirst body\n* Second\nSecond body\n";
    let path = Path::new("enter.org");
    let document = crate::document::OutlineDocument::from_source(
        &crate::document::mode::ORG_MODE,
        source,
        path,
    );
    for width in [100, 54] {
        let screen = ScreenSize { width, height: 30 };
        let mut outcomes = Vec::new();
        for enter in [true, false] {
            let mut app = App::from_document(&document, path, width, 30);
            app.set_point_row(app.view.links()[0].row);
            let hit = app.link_hits()[0].clone();
            let mouse = MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: hit.start as u16,
                row: app.screen_row(hit.row) as u16,
                modifiers: KeyModifiers::NONE,
            };
            let link = app.link_at(mouse).unwrap();
            let mut nav = Navigation::new(app, None, false, path.to_owned());
            let origin = nav.app.current_mark().unwrap();
            let mut messages = MessageLog::default();
            let mut overlay = Overlay::None;
            let pointer_body =
                nav.app
                    .frame_layout()
                    .body_input(crate::tui::window::MouseTarget::Window(
                        nav.app.frame_layout().window,
                    ));
            let job = if enter {
                run_org_enter(&mut nav, &document, &mut messages, &mut overlay, screen)
            } else {
                activate_selected_link(
                    &mut nav,
                    &document,
                    LinkActivation {
                        link,
                        prepared_offset: hit.prepared_offset,
                        external: false,
                        pointer: Some((mouse, pointer_body)),
                    },
                    &mut messages,
                    &mut overlay,
                    screen,
                )
            };
            assert!(job.is_none());
            assert_eq!(nav.app.current_mark().unwrap().source_line, 3);
            assert_eq!(nav.app.link_flash.as_ref().unwrap().line, 3);
            assert_eq!(nav.app.buffer.marks().last(), Some(origin));
            assert!(!nav.app.buffer.marks().active());
            outcomes.push((nav.app.current_mark(), nav.app.buffer.marks().snapshot()));
            assert!(nav.app.pop_mark());
            assert_eq!(nav.app.current_mark().unwrap().source_line, 2);
        }
        assert_eq!(outcomes[0], outcomes[1]);
    }
}

#[test]
fn org_enter_without_a_link_leaves_folds_and_point_unchanged() {
    use crate::tui::{MessageLog, Navigation, Overlay, ScreenSize, run_org_enter};
    let source = "* Unlinked heading\nBody without links.\n* Other\nOther body\n";
    let path = Path::new("unlinked.org");
    let document = crate::document::OutlineDocument::from_source(
        &crate::document::mode::ORG_MODE,
        source,
        path,
    );
    for width in [100, 54] {
        let app = App::new(source, path, width, 30);
        let mut nav = Navigation::new(app, None, false, path.to_owned());
        let mut messages = MessageLog::default();
        let mut overlay = Overlay::None;
        for row in [0, 1] {
            nav.app.set_point_row(row);
            let point = nav.app.current_mark();
            let folds = nav.app.folded.clone();
            assert!(
                run_org_enter(
                    &mut nav,
                    &document,
                    &mut messages,
                    &mut overlay,
                    ScreenSize { width, height: 30 }
                )
                .is_none()
            );
            assert_eq!(nav.app.current_mark(), point);
            assert_eq!(nav.app.folded, folds);
            assert!(nav.app.buffer.marks().is_empty());
        }
    }
}

#[test]
fn source_file_activation_records_one_opening_notice_in_the_shared_dispatcher() {
    use crate::tui::{
        App, LinkActivation, MessageLog, Navigation, Overlay, ScreenSize, activate_selected_link,
    };
    let root = std::env::temp_dir().join(format!("pere-source-link-status-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let origin = root.join("origin.rs");
    std::fs::write(&origin, "fn main() {}\n").unwrap();
    std::fs::write(root.join("target.org"), "* Target\n").unwrap();
    let document = crate::document::OutlineDocument::from_source(
        &crate::document::mode::ORG_MODE,
        "* Host\n",
        &origin,
    );
    let mut nav = Navigation::new(
        App::from_document(&document, &origin, 80, 24),
        None,
        false,
        origin.clone(),
    );
    let source = SourceView::open(
        &FileLink {
            path: origin.clone(),
            revision: None,
            line: None,
            search: None,
            column: None,
        },
        80,
        24,
    )
    .unwrap();
    nav.install_initial_source(source);
    let mut messages = MessageLog::default();
    let job = activate_selected_link(
        &mut nav,
        &document,
        LinkActivation {
            link: "file:target.org".into(),
            prepared_offset: None,
            external: false,
            pointer: None,
        },
        &mut messages,
        &mut Overlay::None,
        ScreenSize {
            width: 80,
            height: 24,
        },
    )
    .expect("file activation starts the existing link transaction");
    let opening = job.opening_status();
    assert_eq!(
        messages
            .entries()
            .filter(|entry| matches!(
                &entry.kind,
                crate::tui::message_log::EntryKind::Notice { text } if text == &opening
            ))
            .count(),
        1
    );
    drop(job);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn resolved_opening_in_log_is_a_link_that_lands_and_following_stays_text() {
    use crate::document::OutlineDocument;
    use crate::tui::{MessageLog, Navigation, Overlay, activate_selected_link, org_enter_link};
    use crate::tui::{ScreenSize, message_log, navigation::Opened};
    let root = std::env::temp_dir().join(format!("pere-log-opening-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let origin = root.join("origin.org");
    let target = root.join("target.org");
    std::fs::write(&origin, "* Host\n[[file:target.org::3][target]]\n").unwrap();
    std::fs::write(&target, "* Target\none\ntwo\nthree\n").unwrap();
    let screen = ScreenSize {
        width: 80,
        height: 24,
    };
    // Enter on the document's one presented link, as a reader would.
    let follow = |nav: &mut Navigation, document: &OutlineDocument| {
        let mut messages = MessageLog::default();
        let mut overlay = Overlay::None;
        let row = nav.app.link_hits()[0].row;
        nav.app.set_point_row(row);
        let activation = org_enter_link(&nav.app).expect("point is on the link");
        let job = activate_selected_link(
            nav,
            document,
            activation,
            &mut messages,
            &mut overlay,
            screen,
        )
        .expect("a file link starts an open");
        let opened =
            finish_classified_link_job(nav, &mut messages, &mut overlay, job, screen).unwrap();
        let Opened::Document(opened) = opened else {
            panic!("document target")
        };
        nav.finish_visit_document(crate::tui::navigation::Return::History, *opened);
        messages
    };

    let source = std::fs::read_to_string(&origin).unwrap();
    let document = OutlineDocument::from_source(&crate::document::mode::ORG_MODE, &source, &origin);
    let mut nav = Navigation::new(
        App::from_document(&document, &origin, 80, 24),
        None,
        false,
        origin.clone(),
    );
    let messages = follow(&mut nav, &document);
    assert_eq!(nav.current_path, target);

    let log_path = std::path::PathBuf::from(message_log::LOG_PATH);
    let text: String = messages.org_source().lines().collect::<Vec<_>>().join("\n") + "\n";
    // The link's own text is relative to origin.org, so it stays plain.
    assert!(text.contains(" Following file:target.org::3\n"), "{text}");
    assert!(text.contains(" Opening file:target.org::3…\n"), "{text}");
    let log =
        OutlineDocument::from_projection(crate::mode::mode_for(&log_path), messages.org_source())
            .unwrap();
    let app = App::from_document(&log, &log_path, 80, 24);
    let hits: Vec<String> = app
        .link_hits()
        .iter()
        .map(|hit| hit.target.clone())
        .collect();
    let resolved = format!("file:{}::line:3", target.display());
    assert_eq!(hits, [resolved], "{text}");

    let mut log_nav = Navigation::new(app, None, false, log_path);
    follow(&mut log_nav, &log);
    assert_eq!(log_nav.current_path, target);
    assert_eq!(log_nav.app.current_mark().unwrap().source_line, 3);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn document_and_source_web_links_share_the_confirmation_action() {
    use crate::tui::{
        App, LinkActivation, MessageLog, Navigation, Overlay, ScreenSize, activate_selected_link,
    };
    let target = "https://example.invalid/path";
    let path = Path::new("web-link.org");
    let source = format!("* Host\n[[{target}][web link]]\n");
    let document = crate::document::OutlineDocument::from_source(
        &crate::document::mode::ORG_MODE,
        &source,
        path,
    );

    let mut document_nav = Navigation::new(
        App::from_document(&document, path, 80, 24),
        None,
        false,
        path.to_owned(),
    );
    let mut document_overlay = Overlay::None;
    let mut document_messages = MessageLog::default();
    assert!(
        activate_selected_link(
            &mut document_nav,
            &document,
            LinkActivation {
                link: target.to_owned(),
                prepared_offset: None,
                external: false,
                pointer: None,
            },
            &mut document_messages,
            &mut document_overlay,
            ScreenSize {
                width: 80,
                height: 24,
            },
        )
        .is_none()
    );
    assert!(matches!(document_overlay, Overlay::Confirm(_)));

    let mut source_nav = Navigation::new(
        App::from_document(&document, path, 80, 24),
        None,
        false,
        path.to_owned(),
    );
    source_nav.install_initial_source(view_from_text(
        &FileLink {
            path: path.to_owned(),
            revision: None,
            line: None,
            search: None,
            column: None,
        },
        &FUNDAMENTAL_MODE,
        "source\n",
        80,
        24,
    ));
    let mut source_overlay = Overlay::None;
    let mut source_messages = MessageLog::default();
    assert!(
        activate_selected_link(
            &mut source_nav,
            &document,
            LinkActivation {
                link: target.to_owned(),
                prepared_offset: None,
                external: false,
                pointer: None
            },
            &mut source_messages,
            &mut source_overlay,
            ScreenSize {
                width: 80,
                height: 24,
            },
        )
        .is_none()
    );
    assert!(matches!(source_overlay, Overlay::Confirm(_)));
    assert_eq!(document_messages.entries().count(), 1);
    assert_eq!(source_messages.entries().count(), 1);
}

#[test]
fn empty_id_and_file_targets_fail_without_changing_either_origin() {
    use crate::tui::{
        App, LinkActivation, MessageLog, Navigation, Overlay, ScreenSize, activate_selected_link,
    };
    let path = Path::new("empty-target.org");
    let source = "* Host\nBody\n";
    let document = crate::document::OutlineDocument::from_source(
        &crate::document::mode::ORG_MODE,
        source,
        path,
    );
    let screen = ScreenSize {
        width: 80,
        height: 24,
    };

    for target in ["id:", "file:"] {
        let mut document_nav = Navigation::new(
            App::from_document(&document, path, screen.width, screen.height),
            None,
            false,
            path.to_owned(),
        );
        let document_key = document_nav.key();
        let document_mark = document_nav.app.current_mark();
        let document_marks = document_nav.app.buffer.marks().snapshot();
        let mut document_messages = MessageLog::default();
        let mut document_overlay = Overlay::None;
        assert!(
            activate_selected_link(
                &mut document_nav,
                &document,
                LinkActivation {
                    link: target.to_owned(),
                    prepared_offset: None,
                    external: false,
                    pointer: None,
                },
                &mut document_messages,
                &mut document_overlay,
                screen,
            )
            .is_none()
        );
        assert_eq!(document_nav.key(), document_key);
        assert_eq!(document_nav.app.current_mark(), document_mark);
        assert_eq!(document_nav.app.buffer.marks().snapshot(), document_marks);
        assert_eq!(
            document_nav.app.echo_message.as_deref(),
            Some(if target == "id:" {
                "Link failed: ID is empty"
            } else {
                "Link failed: file path is empty"
            })
        );
        assert!(document_messages.entries().next().is_none());
        assert!(matches!(document_overlay, Overlay::None));

        let mut source_nav = Navigation::new(
            App::from_document(&document, path, screen.width, screen.height),
            None,
            false,
            path.to_owned(),
        );
        source_nav.install_initial_source(view_from_text(
            &FileLink {
                path: path.to_owned(),
                revision: None,
                line: None,
                search: None,
                column: None,
            },
            &FUNDAMENTAL_MODE,
            "source\n",
            screen.width,
            screen.height,
        ));
        let source_key = source_nav.key();
        let source_mark = source_nav.app.current_mark();
        let source_marks = source_nav.app.buffer.marks().snapshot();
        let mut source_messages = MessageLog::default();
        let mut source_overlay = Overlay::None;
        assert!(
            activate_selected_link(
                &mut source_nav,
                &document,
                LinkActivation {
                    link: target.to_owned(),
                    prepared_offset: None,
                    external: false,
                    pointer: None
                },
                &mut source_messages,
                &mut source_overlay,
                screen,
            )
            .is_none()
        );
        assert_eq!(source_nav.key(), source_key);
        assert_eq!(source_nav.app.current_mark(), source_mark);
        assert_eq!(source_nav.app.buffer.marks().snapshot(), source_marks);
        assert_eq!(
            source_nav.echo_message().map(|(message, _)| message),
            Some(if target == "id:" {
                "Link failed: ID is empty"
            } else {
                "Link failed: file path is empty"
            })
        );
        assert!(source_messages.entries().next().is_none());
        assert!(matches!(source_overlay, Overlay::None));
    }
}

#[test]
fn named_toggle_fold_remains_independent_of_org_enter() {
    use crate::tui::{Navigation, ScreenSize, ViewCommand, run_visibility_command};
    let source = "* Heading\nBody\n";
    let path = Path::new("fold.org");
    let document = crate::document::OutlineDocument::from_source(
        &crate::document::mode::ORG_MODE,
        source,
        path,
    );
    let app = App::new(source, path, 54, 30);
    let offset = app.outline[0].offset;
    let mut nav = Navigation::new(app, None, false, path.to_owned());
    for folded in [true, false] {
        assert!(
            run_visibility_command(
                &mut nav,
                &document,
                None,
                ViewCommand::ToggleFold,
                ScreenSize {
                    width: 54,
                    height: 30
                },
                None
            )
            .is_none()
        );
        assert_eq!(nav.app.folded.contains(&offset), folded);
    }
}

#[test]
fn org_enter_uses_the_first_link_on_the_displayed_row() {
    use crate::tui::buffer::LineLinks;
    let source = "[[* First][first link]]\n\n[[* Second][second link]]\n";
    let mut app = App::new(source, Path::new("rows.org"), 54, 30);
    let hits = app.link_hits();
    app.set_point_row(hits[0].row);
    assert_eq!(
        app.first_link_on_line().map(|link| link.target).as_deref(),
        Some("* First")
    );
    app.set_point_row(hits[1].row);
    assert_eq!(
        app.first_link_on_line().map(|link| link.target).as_deref(),
        Some("* Second")
    );
}

#[test]
fn link_marks_keep_both_ends_and_skip_current_landing() {
    let source = "* Origin\n[[* Target][go]]\n* Target\nbody\n";
    let mut app = App::new(source, Path::new("x.org"), 80, 16);
    app.set_point_row(
        app.view
            .source_lines
            .iter()
            .position(|line| *line == Some(2))
            .unwrap(),
    );
    let origin = app.current_mark().unwrap();
    app.apply_initial_target(&InitialTarget::Jump(JumpTarget::Heading("Target".into())))
        .unwrap();
    mark_state::jump_from(&mut app, Some(origin));
    app.pulse_link_target("* Target");
    let pulse = app.link_flash.as_ref().unwrap();
    assert_eq!(pulse.line, 3);
    let started = pulse.started;
    assert!(!app.expire_link_flash(started + Duration::from_millis(8)));
    assert!(app.expire_link_flash(started + Duration::from_millis(16)));
    assert!(app.expire_link_flash(started + Duration::from_millis(800)));
    assert_eq!(app.buffer.marks().len(), 1);
    assert_eq!(app.buffer.marks().snapshot()[0].source_line, 2);
    assert!(app.pop_mark());
    assert_eq!(app.current_mark().unwrap().source_line, 2);

    app.apply_initial_target(&InitialTarget::Jump(JumpTarget::Heading("Target".into())))
        .unwrap();
    let origin = app.mark_for_line(2, 0, 0);
    mark_state::jump_from(&mut app, origin);
    app.set_point_row(
        app.view
            .source_lines
            .iter()
            .position(|line| *line == Some(4))
            .unwrap(),
    );
    assert!(app.pop_mark());
    assert_eq!(app.current_mark().unwrap().source_line, 2);
}
