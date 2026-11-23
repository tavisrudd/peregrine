//! Generated and help links and registered context authority.

use crate::document::generated::GeneratedContent;
use crate::document::prepared_text::Projection;
use crate::mode::ModeCapabilities as _;
use crate::position::Affinity;
use crate::tui::App;
use crate::tui::motion::PointMotion;
use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use std::path::Path;

/// `?`, `M-x describe-bindings` and `g l` switch the window to the
/// generated buffer through the shared open and buffer switch; `q` returns
/// to the buffer they were used from.
#[test]
fn generated_buffers_open_directly_and_q_returns() {
    let messages = crate::tui::message_log::MessageLog::default();
    let keymap = crate::tui::keymap::Keymap::document_defaults(crate::test_fixtures::catalog());
    for (path, source) in [
        ("/srv/notes/a.org", "* One\nBody.\n"),
        ("/srv/notes/a.md", "# One\n\nBody.\n"),
    ] {
        let path = Path::new(path);
        let app = App::new(source, path, 80, 24);
        let mut nav = crate::tui::navigation::Navigation::new(app, None, false, path.to_owned());
        for command in [
            crate::tui::keymap::Command::Help,
            crate::tui::keymap::Command::ShowLog,
        ] {
            let generated = Path::new(crate::tui::generated_path(command));
            let defaults = std::sync::Arc::new(crate::resource::NavigationContext {
                directory: std::path::PathBuf::from("/session-launch"),
                project_root: None,
            });
            let session =
                super::support::generated_session(&messages, &keymap, nav.major_mode(), &defaults);
            nav.open_generated(generated, &session, 80, 24);
            nav.finish_generated_for_test(80, 24);
            assert_eq!(nav.current_path, generated, "{path:?}");
            assert!(nav.shows_generated());
            let Some(visit) = nav.bury_buffer(80, 24) else {
                panic!("q has a buffer to return to");
            };
            nav.finish_visit_for_test(visit, 80, 24);
            assert_eq!(nav.current_path, path);
        }
    }
}

#[test]
fn generated_help_links_land_in_the_same_snapshot_for_enter_and_pointer() {
    use crate::tui::{
        LinkActivation, MessageLog, Navigation, Overlay, ScreenSize, activate_selected_link,
        run_org_enter,
    };
    let path = Path::new("/outside-launch/notes.org");
    let startup = crate::document::OutlineDocument::from_source(
        &crate::document::mode::ORG_MODE,
        "* Invoker\nBody\n",
        path,
    );
    let defaults = std::sync::Arc::new(crate::resource::NavigationContext {
        directory: std::path::PathBuf::from("/session-launch"),
        project_root: None,
    });
    let keymap = crate::tui::keymap::Keymap::document_defaults(crate::test_fixtures::catalog());
    for mode in [
        &crate::document::mode::ORG_MODE,
        &pere_lang::modes::RUST_MODE,
    ] {
        for width in [100, 54] {
            let screen = ScreenSize { width, height: 30 };
            let mut messages = MessageLog::default();
            let mut session =
                super::support::generated_session(&messages, &keymap, mode, &defaults);
            let contents = crate::mode::HELP_MODE
                .generator()
                .unwrap()
                .request(&session)
                .prepare_for_test();
            let document =
                crate::document::OutlineDocument::from_generated(&crate::mode::HELP_MODE, contents)
                    .unwrap();
            let hits = App::from_document(&document, Path::new(crate::mode::HELP_PATH), width, 30)
                .link_hits();
            let local: Vec<_> = hits
                .into_iter()
                .filter(|hit| hit.target.starts_with('*'))
                .collect();
            assert!(!local.is_empty());
            for hit in local {
                for enter in [true, false] {
                    let app = App::from_document(&startup, path, width, 30);
                    let mut nav = Navigation::new(app, None, false, path.to_owned());
                    session =
                        super::support::generated_session(&messages, &keymap, mode, &defaults);
                    nav.open_generated(Path::new(crate::mode::HELP_PATH), &session, width, 30);
                    nav.finish_generated_for_test(width, 30);
                    let revision = nav.app.buffer.prepared_document().revision();
                    let id = nav.selected_id;
                    nav.app.set_point_row(hit.row);
                    nav.app.point = nav
                        .app
                        .buffer
                        .prepared_document()
                        .position(hit.prepared_offset.unwrap(), Affinity::Before);
                    nav.app.top = hit.row;
                    nav.app.keep_point_visible();
                    let layout = nav.app.frame_layout();
                    let body =
                        layout.body_input(crate::tui::window::MouseTarget::Window(layout.window));
                    let mouse = MouseEvent {
                        kind: MouseEventKind::Down(MouseButton::Left),
                        column: hit.start as u16,
                        row: (hit.row - layout.content_top(nav.app.top) + layout.rects.body.y)
                            as u16,
                        modifiers: KeyModifiers::NONE,
                    };
                    let activation = nav.app.link_hit_at_in(mouse, body).unwrap();
                    assert_eq!(activation.target, hit.target);
                    let mut overlay = Overlay::None;
                    let expected = crate::tui::internal_link(
                        &document,
                        Path::new(crate::mode::HELP_PATH),
                        &hit.target,
                    )
                    .unwrap()
                    .unwrap();
                    let crate::tui::InternalLink::Here(
                        crate::navigation_target::InitialTarget::Jump(
                            crate::navigation_target::JumpTarget::Line(line),
                        ),
                    ) = expected
                    else {
                        panic!("local generated heading")
                    };
                    let job = if enter {
                        run_org_enter(&mut nav, &startup, &mut messages, &mut overlay, screen)
                    } else {
                        activate_selected_link(
                            &mut nav,
                            &startup,
                            LinkActivation {
                                link: activation.target,
                                prepared_offset: activation.prepared_offset,
                                external: false,
                                pointer: Some((mouse, body)),
                            },
                            &mut messages,
                            &mut overlay,
                            screen,
                        )
                    };
                    assert!(job.is_none());
                    assert_eq!(nav.app.current_mark().unwrap().source_line, line);
                    assert_eq!(nav.app.buffer.prepared_document().revision(), revision);
                    assert_eq!(nav.selected_id, id);
                    assert_eq!(
                        nav.filesystem_navigation_context().unwrap().directory,
                        defaults.directory
                    );
                    assert!(
                        nav.app
                            .buffer
                            .prepared_document()
                            .origins()
                            .resolve(hit.prepared_offset.unwrap())
                            .is_none()
                    );
                    let visit = nav.bury_buffer(width, 30).unwrap();
                    nav.finish_visit_for_test(visit, width, 30);
                    assert_eq!(nav.current_path, path);
                }
            }
        }
    }
}

#[test]
fn generated_navigation_does_not_grant_relative_link_authority() {
    let document = crate::document::OutlineDocument::from_generated(
        &crate::document::mode::ORG_MODE,
        GeneratedContent {
            projection: Projection::plain(std::borrow::Cow::Borrowed(
                "* Here\n[[file:relative.org][relative]] [[id:absent][absent]]\n",
            )),
            navigation: Some(std::sync::Arc::new(crate::resource::NavigationContext {
                directory: std::path::PathBuf::from("/session-launch"),
                project_root: None,
            })),
        },
    )
    .unwrap();
    let app = App::from_document(&document, Path::new(crate::mode::HELP_PATH), 100, 30);
    let hits = app.link_hits();
    let mut nav = crate::tui::navigation::Navigation::new(
        app,
        None,
        false,
        std::path::PathBuf::from(crate::mode::HELP_PATH),
    );
    for hit in hits {
        let before = nav.app.current_mark();
        assert!(
            crate::tui::activate_selected_link(
                &mut nav,
                &document,
                crate::tui::LinkActivation {
                    link: hit.target,
                    prepared_offset: hit.prepared_offset,
                    external: false,
                    pointer: None
                },
                &mut crate::tui::MessageLog::default(),
                &mut crate::tui::Overlay::None,
                crate::tui::ScreenSize {
                    width: 100,
                    height: 30
                }
            )
            .is_none()
        );
        assert_eq!(
            nav.app.echo_message.as_deref(),
            Some("This link has no source file position")
        );
        assert_eq!(nav.app.current_mark(), before);
    }
    let resource = document.resource();
    assert!(
        resource.origin.is_none()
            && resource.backing_path.is_none()
            && resource.file_stamp.is_none()
    );
}

#[test]
fn registered_generated_context_precedes_a_local_heading() {
    let path = crate::frontend::virtual_path("cards:help").unwrap();
    let document = crate::document::OutlineDocument::from_projection(
        &crate::mode::HELP_MODE,
        Projection::plain(std::borrow::Cow::Borrowed("* Here\n[[* Here][local]]\n")),
    )
    .unwrap();
    let app = App::from_document(&document, &path, 100, 30);
    let hit = app.link_hits().pop().unwrap();
    let mut nav = crate::tui::navigation::Navigation::new(app, None, false, path);
    let before = nav.app.current_mark();
    let job = crate::tui::activate_selected_link(
        &mut nav,
        &document,
        crate::tui::LinkActivation {
            link: hit.target,
            prepared_offset: hit.prepared_offset,
            external: false,
            pointer: None,
        },
        &mut crate::tui::MessageLog::default(),
        &mut crate::tui::Overlay::None,
        crate::tui::ScreenSize {
            width: 100,
            height: 30,
        },
    );
    assert!(
        job.is_some(),
        "registered resource resolution precedes local lookup"
    );
    assert_eq!(nav.app.current_mark(), before);
    drop(job);
}

#[test]
fn statistics_chart_draws_cached_colors_without_warm_allocations() {
    use crate::tui::{
        Canvas,
        interaction_statistics::{Kind, Outcome, Statistics},
    };
    let mut statistics = Statistics::default();
    for (kind, us) in [
        (Kind::Key, 100),
        (Kind::Wheel, 2_000),
        (Kind::Resize, 10_000),
        (Kind::File, 20_000),
        (Kind::Socket, 40_000),
    ] {
        statistics.record(
            kind,
            Outcome::Presented,
            std::time::Duration::from_micros(us),
        );
    }
    for width in [100, 54] {
        let snapshot = statistics.snapshot(width);
        let document = crate::document::OutlineDocument::from_projection(
            &crate::mode::INTERACTION_STATS_MODE,
            snapshot.projection,
        )
        .unwrap();
        let mut app = App::from_document(
            &document,
            Path::new(crate::mode::INTERACTION_STATS_PATH),
            width,
            60,
        );
        let timeline = app
            .view
            .plain_rows()
            .position(|row| row.contains("Recent events"))
            .expect("timeline heading");
        app.set_point_row(timeline);
        app.top = timeline;
        let mut canvas = Canvas::new(width, 60);
        app.draw(&mut canvas).unwrap();
        let colors: std::collections::HashSet<_> = (0..60)
            .flat_map(|y| canvas.row(y).iter())
            .filter(|cell| (0x2801..=0x28ff).contains(&cell.glyph))
            .map(|cell| canvas.palette.rgb_of(cell.fg))
            .collect();
        assert!(
            colors.len() >= 3,
            "event types need distinct chart colors: {colors:?}"
        );
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..20 {
                canvas.begin_frame(width, 60);
                app.draw(&mut canvas).unwrap();
            }
        });
        assert_eq!(
            allocations, 0,
            "cached chart painting must allocate nothing"
        );
    }
}

/// A generated buffer over the query provider's 64 KiB threshold has no mode
/// preparation, so no mode update can replace its generated styling with a
/// plain re-parse of its text.
#[test]
fn generated_buffer_over_the_query_threshold_keeps_its_styling() {
    use crate::document::mode::runtime::RequestUpdate;
    use crate::document::prepared_text::SourceFace;
    let text = format!("* Heading\n{}", "generated row\n".repeat(6_000));
    assert!(text.len() > 64 * 1024);
    let mut projection = Projection::plain(std::borrow::Cow::Owned(text));
    projection.appearance = vec![SourceFace {
        start: 2,
        end: 9,
        face: crate::faces::LINK,
        background: None,
    }];
    let document = crate::document::OutlineDocument::from_projection(
        &crate::mode::INTERACTION_STATS_MODE,
        projection,
    )
    .unwrap();
    let path = Path::new(crate::mode::INTERACTION_STATS_PATH);
    let app = App::from_document(&document, path, 100, 30);
    let mut nav = crate::tui::navigation::Navigation::new(app, None, false, path.to_owned());
    assert_eq!(nav.request_mode_update(), RequestUpdate::Unsupported);
    assert!(nav.mode_update_due().is_none());
    assert!(nav.poll_mode_update(100, 30).is_none());
    assert!(!nav.app.buffer.prepared_document().appearance().is_empty());
}
