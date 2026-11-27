use super::*;
use crate::document::generated::Region;
use crate::position::Affinity;
use crate::tui::canvas::Canvas;
use crate::tui::mark_state;

fn linked() -> App {
    let source = "#+STARTUP: showall\n* Origin\n[[*Alpha][alpha]] then [[*Beta][beta]]\n\nplain row\n\n* Alpha\nAlpha body\n* Beta\nBeta body\n";
    let path = std::path::Path::new("preview.org");
    let resource = crate::resource::ResourceData::from_file(source.as_bytes().to_vec(), None, path);
    let document =
        OutlineDocument::from_resource(crate::mode::mode_for(path), resource, path).unwrap();
    App::from_test_document(&document, path, 100, 30)
}
fn plain_row(app: &App) -> usize {
    app.view
        .plain_rows()
        .position(|row| row.contains("plain row"))
        .unwrap()
}

#[test]
fn direct_preview_command_retains_session_through_window_and_projection_facades() {
    use crate::tui::{frame_state, keymap::Command};
    use std::sync::Arc;

    let fixture = frame_state::Fixture::new("preview-facade-context");
    for attached in [false, true] {
        let mut runtime = frame_state::session(&fixture, 100);
        runtime.navigation.app = linked();
        runtime
            .navigation
            .app
            .configure_registry(runtime.registry.clone());
        if attached {
            runtime.navigation.app = runtime.navigation.app.attached_view(100, 30, None);
        } else {
            let next = linked();
            runtime.navigation.app.adopt_stage(next);
        }
        let app = &mut runtime.navigation.app;
        app.set_point_row(app.link_hits()[0].row);
        crate::tui::commands::link_preview_mode(&mut runtime, Command::OrgLinkPreviewMode).unwrap();
        let app = &mut runtime.navigation.app;
        let preview = &app.link_preview.as_ref().unwrap().preview;
        assert!(
            preview
                .registry()
                .is_some_and(|registry| Arc::ptr_eq(registry, &runtime.registry)),
            "companion must use the production session snapshot; attached={attached}"
        );
        app.poll_link_preview(false, Duration::ZERO);
        assert!(app.link_preview.as_ref().unwrap().selected.is_some());
    }
}
fn requested_context(app: &App) -> Option<crate::event_trace::Context> {
    app.link_preview
        .as_ref()
        .unwrap()
        .preview
        .requested_context()
}
/// Movement under `context`, as a dispatched key moves point.
fn move_under(app: &mut App, context: crate::event_trace::Context, row: usize) {
    use crate::event_trace;
    let _context = event_trace::context_guard(context);
    let _command = event_trace::command_guard(Some(event_trace::CommandIdentity {
        namespace: &["core"],
        mode: None,
        name: "previous-line",
    }));
    app.point_motion_started();
    app.set_point_row(row);
}

#[test]
fn preview_load_records_under_the_last_movement_before_it() {
    let _observation = crate::wake::NotificationContext::observe_workers_scope_for_test();
    use crate::event_trace::{self, Context};
    let mut app = linked();
    app.reflow(100, 30);
    let link_row = app.link_hits()[0].row;
    app.set_point_row(link_row);
    // The enabling command owns the first load, not earlier movement.
    move_under(
        &mut app,
        Context::root(event_trace::new_event_id()),
        link_row,
    );
    let toggle = Context::root(event_trace::new_event_id());
    {
        let _context = event_trace::context_guard(toggle);
        app.toggle_link_preview();
    }
    // The poll turn runs under no event or an unrelated one; neither
    // claims the load.
    let poll_turn = Context::root(event_trace::new_event_id());
    let _ambient = event_trace::context_guard(poll_turn);
    app.poll_link_preview(false, Duration::ZERO);
    assert_eq!(requested_context(&app), Some(toggle));
    assert!(app.link_preview.as_ref().unwrap().owner.is_none());

    // Coalesced movement: the latest key before the poll owns the load,
    // and an owner whose poll selected nothing does not linger.
    let mut app = linked();
    app.reflow(100, 30);
    let plain = plain_row(&app);
    app.set_point_row(plain);
    app.toggle_link_preview();
    app.poll_link_preview(false, Duration::ZERO);
    // The companion's pane narrows the host; lay it out again.
    app.reflow(100, 30);
    move_under(&mut app, Context::root(event_trace::new_event_id()), plain);
    app.poll_link_preview(false, Duration::ZERO);
    assert!(app.link_preview.as_ref().unwrap().owner.is_none());
    assert_eq!(requested_context(&app), None);
    let first = Context::root(event_trace::new_event_id());
    let last = Context::root(event_trace::new_event_id());
    move_under(&mut app, first, link_row);
    move_under(&mut app, last, link_row);
    app.poll_link_preview(false, Duration::ZERO);
    assert_eq!(requested_context(&app), Some(last));
    assert!(app.link_preview.as_ref().unwrap().owner.is_none());
}

fn hover_fixture() -> App {
    let mut app = linked();
    let plain = plain_row(&app);
    app.set_point_row(plain);
    app.toggle_link_preview();
    app.poll_link_preview(false, Duration::ZERO);
    app.reflow(100, 30);
    app
}

fn hover_mouse(
    app: &App,
    index: usize,
) -> (
    crossterm::event::MouseEvent,
    Option<super::super::window::InputRegion>,
) {
    let hit = app.link_hits()[index].clone();
    let layout = app.frame_layout();
    let body = layout.body_input(super::super::window::MouseTarget::Window(layout.window));
    let mouse = crossterm::event::MouseEvent {
        kind: crossterm::event::MouseEventKind::Moved,
        column: (body.unwrap().origin.0 + hit.start) as u16,
        row: (body.unwrap().origin.1 + hit.row - app.top) as u16,
        modifiers: crossterm::event::KeyModifiers::NONE,
    };
    (mouse, body)
}

fn hover_under(app: &mut App, context: crate::event_trace::Context, index: usize) {
    use crate::event_trace;
    let (mouse, body) = hover_mouse(app, index);
    let _context = event_trace::context_guard(context);
    let _command = event_trace::command_guard(Some(event_trace::CommandIdentity {
        namespace: &["core"],
        mode: None,
        name: "mouse-move",
    }));
    app.update_hover_in(mouse, body);
}

#[test]
fn hover_load_records_under_the_winning_pointer_event() {
    let _observation = crate::wake::NotificationContext::observe_workers_scope_for_test();
    use crate::event_trace::{self, Context};
    let mut app = hover_fixture();
    let first = Context::root(event_trace::new_event_id());
    let last = Context::root(event_trace::new_event_id());
    hover_under(&mut app, first, 0);
    hover_under(&mut app, last, 1);
    let _ambient = event_trace::context_guard(Context::root(event_trace::new_event_id()));
    app.poll_link_preview(false, Duration::ZERO);
    assert_eq!(requested_context(&app), Some(last));
}

#[test]
fn hover_owner_does_not_survive_a_miss_or_revision_change() {
    let _observation = crate::wake::NotificationContext::observe_workers_scope_for_test();
    use crate::event_trace::{self, Context};
    let mut app = hover_fixture();
    let pointer = Context::root(event_trace::new_event_id());
    hover_under(&mut app, pointer, 0);
    let mouse = crossterm::event::MouseEvent {
        kind: crossterm::event::MouseEventKind::Moved,
        column: 0,
        row: 0,
        modifiers: crossterm::event::KeyModifiers::NONE,
    };
    app.update_hover_in(mouse, None);
    app.poll_link_preview(false, Duration::ZERO);
    assert!(app.link_preview.as_ref().unwrap().hover_owner.is_none());
    assert_eq!(requested_context(&app), None);

    hover_under(&mut app, pointer, 0);
    let other = linked();
    app.link_preview
        .as_mut()
        .unwrap()
        .hover_owner
        .as_mut()
        .unwrap()
        .0 = other.buffer.prepared_document().revision();
    let _ambient = event_trace::context_guard(Context::root(event_trace::new_event_id()));
    app.poll_link_preview(false, Duration::ZERO);
    assert_eq!(requested_context(&app), None);
    assert!(app.link_preview.as_ref().unwrap().hover_owner.is_none());
}

#[test]
fn unstamped_hover_and_later_reprojection_do_not_borrow_poll_owner() {
    let _observation = crate::wake::NotificationContext::observe_workers_scope_for_test();
    use crate::event_trace::{self, Context};
    let mut app = hover_fixture();
    let (mouse, body) = hover_mouse(&app, 0);
    app.update_hover_in(mouse, body);
    let _ambient = event_trace::context_guard(Context::root(event_trace::new_event_id()));
    app.poll_link_preview(false, Duration::ZERO);
    assert_eq!(requested_context(&app), None);
    assert!(app.link_preview.as_ref().unwrap().hover_owner.is_none());
    app.reflow(90, 30);
    app.poll_link_preview(false, Duration::ZERO);
    assert_eq!(requested_context(&app), None);
}

#[test]
fn hover_request_carries_pointer_command_to_preview_worker() {
    let _observation = crate::wake::NotificationContext::observe_workers_scope_for_test();
    use crate::event_trace::{self as trace, Context, Phase, Record};
    if !crate::test_fixtures::run_isolated(
        "tui::link_preview::tests::hover_request_carries_pointer_command_to_preview_worker",
        |_| {},
    ) {
        return;
    }
    let mut reader = trace::start_session(256, 64, std::time::Instant::now()).unwrap();
    let mut app = hover_fixture();
    let pointer = Context::root(trace::new_event_id());
    hover_under(&mut app, pointer, 1);
    let _ambient = trace::context_guard(Context::root(trace::new_event_id()));
    app.poll_link_preview(false, Duration::ZERO);
    let preview = app.link_preview.as_mut().unwrap().preview_for_test();
    let worker = preview.requested_context().unwrap();
    preview.settle_for_test();
    trace::flush();
    let mut records = Vec::new();
    while let Ok(batch) = reader.try_recv() {
        records.extend(batch.records[..batch.len].iter().flatten().copied());
    }
    assert!(records.iter().any(|record| matches!(record,
        Record::PreviewCause { id, initiating, command: Some(command) }
            if *id == worker.event_id && *initiating == pointer && command.name == "mouse-move")));
    assert!(records.iter().any(|record| matches!(record,
        Record::Span { id, phase: Phase::WorkerTask, .. } if *id == worker.event_id)));
}

#[test]
fn warm_hover_with_companion_allocates_nothing() {
    let mut app = hover_fixture();
    let (mouse, body) = hover_mouse(&app, 0);
    app.update_hover_in(mouse, body);
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..8 {
            std::hint::black_box(app.update_hover_in(mouse, body));
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn movement_owner_capture_and_install_allocate_nothing() {
    use crate::event_trace::{self, Context};
    let mut app = linked();
    let key = Context::root(event_trace::new_event_id());
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for context in [None, Some(key)] {
            {
                let _context = context.map(event_trace::context_guard);
                app.point_motion_started();
            }
            let _installed = app.cursor_visibility.motion_owner().enter();
            assert_eq!(event_trace::current(), context);
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn closing_explicit_companion_preserves_the_host_snapshot_and_point() {
    let mut app = linked();
    let revision = app.buffer.prepared_document().revision();
    let point = app.source_point().cloned();
    let mut companion = Companion::new();
    companion.explicit = true;
    app.link_preview = Some(Box::new(companion));
    app.link_preview_space = LinkPreviewSpace::Below;
    assert!(app.close_explicit_preview());
    assert!(!app.close_explicit_preview());
    assert_eq!(app.buffer.prepared_document().revision(), revision);
    assert_eq!(app.source_point(), point.as_ref());
    assert_eq!(app.link_preview_space, LinkPreviewSpace::Disabled);
}
#[test]
fn base_directory_preview_cache_separates_inherited_targets() {
    let source = "* First\n:PROPERTIES:\n:BASE-DIRECTORY: /first\n:END:\n[[file:item.org]]\n* Second\n:PROPERTIES:\n:BASE-DIRECTORY: /second\n:END:\n[[file:item.org]] then [[file:item.org]]\n* Third\n:PROPERTIES:\n:BASE-DIRECTORY: /second\n:END:\n[[file:item.org]]\n";
    let path = std::path::Path::new("/packet.org");
    let document = OutlineDocument::from_source(crate::mode::mode_for(path), source, path);
    let mut companion = Companion::new();
    let mut identities = Vec::new();
    for (offset, _) in source.match_indices("file:item.org") {
        companion.update(
            &document,
            Some(PreviewLink {
                target: "file:item.org",
                anchor: false,
                card: false,
                owned: false,
                minimum_columns: 0,
                prepared_offset: offset,
            }),
            |_| None,
            (path, &None),
            None,
            Duration::ZERO,
        );
        identities.push(
            companion
                .selected
                .as_ref()
                .unwrap()
                .preparation
                .as_ref()
                .unwrap()
                .identity(),
        );
    }
    assert_ne!(identities[0], identities[1]);
    assert_eq!(identities[1], identities[2]);
    assert_eq!(identities[1], identities[3]);
    assert_eq!(companion.requests.len(), 2);
}

#[test]
fn below_inspection_reclaims_modeline_and_outside_gap_without_allocations() {
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for width in [20, 54, 100] {
            for height in [8, 12, 30, 80] {
                let owner = FrameLayout::single(
                    super::super::ScreenSize { width, height },
                    super::super::window::PanelRequest::default(),
                    0,
                );
                let rect = Rect {
                    x: 3,
                    y: 4,
                    width,
                    height: height / 2,
                };
                let allocation = Companion::allocation(rect, false, true);
                let layout = allocation.layout(owner);
                assert_eq!(layout.rects.modeline.height, 0);
                assert_eq!(layout.rects.header.height, 0);
                assert_eq!(
                    layout.rects.body.y + layout.rects.body.height,
                    rect.y + rect.height - 1
                );
                assert!(allocation.contains_body(owner, layout.rects.body.y, layout.rects.body.x));
                assert!(!allocation.contains_body(
                    owner,
                    rect.y + rect.height - 1,
                    layout.rects.body.x
                ));
            }
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn enabled_without_target_reserves_blank_pane() {
    for width in [100, 54] {
        let mut app = linked();
        assert!(app.preview_link(false).is_none());
        app.reflow(width, 30);
        app.toggle_link_preview();
        app.poll_link_preview(false, Duration::ZERO);
        app.reflow(width, 30);
        app.poll_link_preview(false, Duration::ZERO);
        let layout = app.frame_layout();
        let rect = layout.link_preview.unwrap();
        let companion = app.link_preview.as_mut().unwrap();
        assert!(companion.visible);
        assert!(companion.selected.is_none());
        let mut canvas = Canvas::new(width, 30);
        companion.draw(&mut canvas, layout, rect).unwrap();
        let provider = Companion::provider_layout(layout, rect);
        for row in provider.rects.body.y..provider.rects.body.y + provider.rects.body.height {
            let text = canvas.row_text(row);
            assert!(
                text.chars()
                    .skip(provider.rects.body.x)
                    .take(provider.rects.body.width)
                    .all(char::is_whitespace)
            );
        }
        if width >= 80 {
            assert!(canvas.row_text(rect.y).contains('┌'));
            assert!(canvas.row_text(rect.y + rect.height - 1).trim().is_empty());
        } else {
            assert_eq!(provider.rects.modeline.height, 0);
            assert_eq!(provider.rects.body.width, rect.width);
            assert_eq!(
                provider.rects.body.y + provider.rects.body.height,
                rect.y + rect.height - 1
            );
            assert!(canvas.row_text(rect.y + rect.height - 1).contains('─'));
        }
    }
}

#[test]
fn error_uses_body_without_header() {
    let path = std::path::Path::new("preview.org");
    let document = OutlineDocument::from_source(
        crate::mode::mode_for(path),
        "#+STARTUP: showall\n* Origin\n[[https://example.com][external]]\n",
        path,
    );
    let mut app = App::from_test_document(&document, path, 100, 30);
    app.set_point_row(app.link_hits()[0].row);
    app.toggle_link_preview();
    app.poll_link_preview(false, Duration::ZERO);
    app.reflow(100, 30);
    app.poll_link_preview(false, Duration::ZERO);
    let layout = app.frame_layout();
    let rect = layout.link_preview.unwrap();
    let companion = app.link_preview.as_mut().unwrap();
    companion.preview.settle_for_test();
    let error = companion.preview.error().unwrap().to_owned();
    let mut canvas = Canvas::new(100, 30);
    companion.draw(&mut canvas, layout, rect).unwrap();
    let provider = Companion::provider_layout(layout, rect);
    assert_eq!(provider.rects.header.height, 0);
    assert_eq!(provider.rects.body.y, rect.y + 1);
    let body = canvas.row_text(provider.rects.body.y);
    let shown: String = body
        .chars()
        .skip(provider.rects.body.x)
        .take(provider.rects.body.width)
        .collect();
    assert_eq!(
        shown.trim_end(),
        &error[..provider.rects.body.width.min(error.len())]
    );
}

#[test]
fn source_preview_last_visible_function_has_syntax_after_settlement() {
    let source = "// source preview\n".to_owned()
        + &(0..200)
            .map(|i| format!("fn item_{i:03}() {{ let number = {i}; }}\n"))
            .collect::<String>();
    let fixture = crate::test_fixtures::FixtureDir::new(&[("target.rs", source.as_bytes())]);
    let path = fixture.path().join("origin.org");
    let text = "#+STARTUP: showall\n* Origin\n[[file:target.rs][rust target]]\n";
    let document = OutlineDocument::from_source(crate::mode::mode_for(&path), text, &path);
    let mut app = App::from_test_document(&document, &path, 100, 30);
    app.set_point_row(app.link_hits()[0].row);
    app.toggle_link_preview();
    app.poll_link_preview(false, Duration::ZERO);
    app.reflow(100, 30);
    app.poll_link_preview(false, Duration::ZERO);
    let natural = app.frame_layout();
    // The frame resolves the host's reclaimed header before allocating
    // its companion. Exercise that real placement, not the natural layout.
    let layout = natural.sharing_rows(natural);
    let rect = layout.link_preview.unwrap();
    let companion = app.link_preview.as_mut().unwrap();
    companion.preview.settle_styling_for_test();
    let body = Companion::provider_layout(layout, rect).rects.body;
    let fitted_body = companion.preview.frame_layout().unwrap().rects.body;
    let mut canvas = Canvas::new(100, 30);
    companion.draw(&mut canvas, layout, rect).unwrap();
    let first = body.y + 1;
    let last = body.y + body.height - 1;
    assert!(canvas.row_text(last).contains("fn item_"));
    // Match keyword, declaration name, binding keyword and literal syntax
    // against the same semantic spans in the preceding complete functions.
    // No cursor, current-line or search overlay supplies these foregrounds.
    for column in [0, 3, 16, 29] {
        assert_eq!(
            canvas.row(last)[body.x + column].fg,
            canvas.row(first)[body.x + column].fg,
            "last function syntax at column {column}; fitted={fitted_body:?} painted={body:?}"
        );
    }
    companion
        .preview
        .assert_source_syntax_bounds_for_test(body.height, true);
    assert_ne!(
        canvas.row(first)[body.x].fg,
        canvas.row(first)[body.x + 14].fg
    );
}

#[test]
fn source_preview_bounds_cover_wrapping_resizing_and_other_modes() {
    for (extension, source, marker) in [
        (
            "rs",
            "// wrapped source\n".to_owned()
                + &(0..200)
                    .map(|i| {
                        format!(
                            "fn item_{i:03}() {{ let value = \"{}\"; }}\n",
                            "colored string ".repeat(8)
                        )
                    })
                    .collect::<String>(),
            "fn item_",
        ),
        (
            "py",
            "# python source\n".to_owned()
                + &(0..200)
                    .map(|i| format!("def item_{i:03}(): return {i}\n"))
                    .collect::<String>(),
            "def item_",
        ),
    ] {
        for width in [100, 54] {
            let name = format!("target.{extension}");
            let fixture = crate::test_fixtures::FixtureDir::new(&[(&name, source.as_bytes())]);
            let path = fixture.path().join("origin.org");
            let text = format!("#+STARTUP: showall\n* Origin\n[[file:{name}][target]]\n");
            let document = OutlineDocument::from_source(crate::mode::mode_for(&path), &text, &path);
            let mut app = App::from_test_document(&document, &path, width, 30);
            app.set_point_row(app.link_hits()[0].row);
            app.toggle_link_preview();
            for (step, (width, height)) in [(width, 30), (width, 36), (54, 30), (100, 30)]
                .into_iter()
                .enumerate()
            {
                app.reflow(width, height);
                app.poll_link_preview(false, Duration::ZERO);
                let natural = app.frame_layout();
                let layout = natural.sharing_rows(natural);
                let rect = layout.link_preview.unwrap();
                let companion = app.link_preview.as_mut().unwrap();
                companion.preview.settle_styling_for_test();
                let body = Companion::provider_layout(layout, rect).rects.body;
                companion
                    .preview
                    .assert_source_syntax_bounds_for_test(body.height, step == 0);
                let mut canvas = Canvas::new(width, height);
                companion.draw(&mut canvas, layout, rect).unwrap();
                assert!(canvas.text_rows().iter().any(|row| row.contains(marker)));
                if extension == "py" {
                    let functions: Vec<_> = (body.y..body.y + body.height)
                        .filter(|row| canvas.row_text(*row).contains(marker))
                        .collect();
                    for column in [0, 4, 16] {
                        assert_eq!(
                            canvas.row(*functions.last().unwrap())[body.x + column].fg,
                            canvas.row(functions[0])[body.x + column].fg
                        );
                    }
                    assert_ne!(
                        canvas.row(functions[0])[body.x].fg,
                        canvas.row(functions[0])[body.x + 3].fg
                    );
                }
            }
        }
    }
}

#[test]
fn directory_link_companion_shows_shared_listing_at_desktop_and_phone_sizes() {
    let fixture = crate::test_fixtures::FixtureDir::new(&[
        ("folder/child.rs", b"fn child() {}\n"),
        ("folder/deep/nested.org", b"* Nested\n"),
    ]);
    let path = fixture.path().join("origin.org");
    let document = OutlineDocument::from_source(
        crate::mode::mode_for(&path),
        "#+STARTUP: showall\n* Origin\n[[file:folder][Directory]]\n",
        &path,
    );
    let mut app = App::from_test_document(&document, &path, 100, 30);
    app.set_point_row(app.link_hits()[0].row);
    app.toggle_link_preview();
    for (width, height) in [(100, 30), (54, 30), (100, 40)] {
        app.reflow(width, height);
        app.poll_link_preview(false, Duration::ZERO);
        let layout = app.link_preview_layout();
        let rect = layout.link_preview.unwrap();
        let companion = app.link_preview.as_mut().unwrap();
        companion.preview.settle_for_test();
        assert_eq!(companion.preview.error(), None);
        let mut canvas = Canvas::new(width, height);
        companion.draw(&mut canvas, layout, rect).unwrap();
        let text = canvas.text_rows().join("\n");
        assert!(text.contains("child.rs"), "{text}");
        assert!(text.contains("deep/"), "{text}");
        assert!(!text.contains("Search:"), "{text}");
    }
}

#[test]
fn directory_link_companion_keeps_bounded_and_unreadable_notices() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = crate::test_fixtures::FixtureDir::new(&[("folder/child.rs", b"")]);
    let folder = fixture.path().join("folder");
    for index in 0..200 {
        let child = folder.join(format!("item-{index:03}"));
        std::fs::create_dir(&child).unwrap();
        std::fs::write(child.join("first.txt"), "").unwrap();
        std::fs::write(child.join("second.txt"), "").unwrap();
    }
    let path = fixture.path().join("origin.org");
    let document = OutlineDocument::from_source(
        crate::mode::mode_for(&path),
        "#+STARTUP: showall\n* Origin\n[[file:folder][Directory]]\n",
        &path,
    );
    for unreadable in [false, true] {
        if unreadable {
            std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o000)).unwrap();
        }
        let mut app = App::from_test_document(&document, &path, 100, 30);
        app.set_point_row(app.link_hits()[0].row);
        app.toggle_link_preview();
        app.poll_link_preview(false, Duration::ZERO);
        let layout = app.link_preview_layout();
        let rect = layout.link_preview.unwrap();
        let companion = app.link_preview.as_mut().unwrap();
        companion.preview.settle_for_test();
        // Restore access before assertions so fixture cleanup also works
        // if the rendered notice regresses.
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(companion.preview.error(), None);
        let mut canvas = Canvas::new(100, 30);
        companion.draw(&mut canvas, layout, rect).unwrap();
        let text = canvas.text_rows().join("\n");
        assert!(text.contains("folder/"), "{text}");
        assert!(text.contains('…'), "{text}");
        if unreadable {
            assert!(!text.contains("item-000"), "{text}");
        } else {
            assert!(text.contains("item-000"), "{text}");
            assert!(!text.contains("item-199"), "{text}");
        }
    }
}

#[test]
fn ordinary_link_companions_do_not_hold_the_host_interaction() {
    let mut app = linked();
    app.set_point_row(app.link_hits()[0].row);
    app.toggle_link_preview();
    app.poll_link_preview(false, Duration::ZERO);
    let companion = app.link_preview.as_ref().unwrap();
    assert_eq!(
        companion.preview.readiness(),
        PreviewReadiness::Asynchronous
    );
    assert!(!companion.waiting());
    assert!(!companion.holding_frame());
}

#[test]
fn ready_companion_uses_full_pane_without_duplicate_target_label() {
    let mut app = linked();
    app.set_point_row(app.link_hits()[0].row);
    app.toggle_link_preview();
    app.poll_link_preview(false, Duration::ZERO);
    app.reflow(100, 30);
    app.poll_link_preview(false, Duration::ZERO);
    let layout = app.link_preview_layout();
    let rect = layout.link_preview.unwrap();
    let companion = app.link_preview.as_mut().unwrap();
    companion.preview.settle_for_test();
    let mut canvas = Canvas::new(100, 30);
    companion.draw(&mut canvas, layout, rect).unwrap();
    for row in rect.y..rect.y + rect.height - 1 {
        let cells = canvas.row(row);
        assert_eq!(cells[rect.x].fg, cells[rect.x + rect.width - 1].fg);
    }
    let text = (rect.y..rect.y + rect.height)
        .map(|row| {
            canvas
                .row_text(row)
                .chars()
                .skip(rect.x)
                .take(rect.width)
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !text.contains("#*Alpha"),
        "ready target label repeats provider information"
    );
    assert!(!text.contains("Loading:"));
    assert_eq!(
        text.matches("preview.org").count(),
        1,
        "filename is owned by modeline"
    );
    let provider = companion.preview.frame_layout().unwrap();
    assert_eq!(provider.echo.y + provider.echo.height, rect.height - 1);
    let placed = Companion::provider_layout(layout, rect);
    assert_eq!(provider.rects.header.height, 0);
    assert_eq!(provider.rects.body.height, placed.rects.body.height);
    assert_eq!(placed.rects.header.height, 0);
    assert_eq!(placed.echo.height, 0);
    assert_eq!(placed.rects.modeline.y + 1, rect.y + rect.height - 2);
}

#[test]
fn companion_click_opens_the_proved_source_column_and_restores_intent_on_return() {
    let path = std::path::PathBuf::from("preview.org");
    let mut nav = super::super::navigation::Navigation::new(linked(), None, false, path.clone());
    let app = &mut nav.app;
    app.set_point_row(app.link_hits()[0].row);
    let origin = app.source_point().cloned();
    app.toggle_link_preview();
    app.poll_link_preview(false, Duration::ZERO);
    app.reflow(100, 30);
    app.poll_link_preview(false, Duration::ZERO);
    app.link_preview.as_mut().unwrap().preview.settle_for_test();
    app.poll_link_preview(false, Duration::ZERO);
    let layout = app.frame_layout();
    let rect = layout.link_preview.unwrap();
    let body = Companion::provider_layout(layout, rect).rects.body;
    let mut canvas = Canvas::new(100, 30);
    app.link_preview
        .as_mut()
        .unwrap()
        .draw(&mut canvas, layout, rect)
        .unwrap();
    let row = (body.y..body.y + body.height)
        .find(|&row| canvas.row_text(row).contains("Alpha body"))
        .unwrap();
    let column = canvas
        .row_text(row)
        .split_once("Alpha body")
        .unwrap()
        .0
        .chars()
        .count()
        + 6;
    assert!(Companion::contains_body(layout, row, column));
    assert!(!Companion::contains_body(layout, rect.y, column));
    let owner = nav
        .displayed_identity
        .as_ref()
        .unwrap()
        .runtime()
        .unwrap()
        .buffer;
    nav.app
        .link_preview
        .as_mut()
        .unwrap()
        .stage_paint(owner, layout);
    nav.app.link_preview.as_mut().unwrap().commit_paint(Some(1));
    let foreign_owner = nav
        .store
        .register(
            super::super::buffer_store::Provisional {
                key: super::super::buffer_store::ResourceKey(path.with_file_name("foreign"), None),
                payload: (),
            },
            crate::mode::mode_for(&path),
        )
        .unwrap()
        .lease
        .runtime()
        .buffer;
    assert_ne!(foreign_owner, owner);
    assert!(
        !nav.open_link_preview_point(
            foreign_owner,
            super::super::keymap::Command::PreviewOpenPoint,
            row,
            column,
            Some(1),
            (100, 30),
        )
        .unwrap()
    );
    assert!(
        !nav.open_link_preview_point(
            owner,
            super::super::keymap::Command::PreviewOpenPoint,
            row,
            column,
            Some(0),
            (100, 30),
        )
        .unwrap()
    );
    assert_eq!(nav.current_path, path);
    let epoch = nav.app.cursor_visibility.motion_epochs().0;
    assert!(
        nav.open_link_preview_point(
            owner,
            super::super::keymap::Command::PreviewOpenPoint,
            row,
            column,
            Some(1),
            (100, 30),
        )
        .unwrap()
    );
    assert_eq!(nav.current_path, path);
    assert_eq!(
        nav.location()
            .source_mark()
            .exact
            .unwrap()
            .literal()
            .unwrap()
            .byte(),
        linked().source.find("Alpha body").unwrap() + 6
    );
    assert!(nav.app.cursor_visibility.motion_epochs().0 > epoch);
    assert!(nav.app.pop_mark());
    assert_eq!(
        nav.app.source_point().map(|point| point.byte()),
        origin.map(|point| point.byte())
    );
    assert!(nav.app.link_preview.is_some());
    assert!(nav.app.link_preview.as_ref().unwrap().offset.is_none());
    nav.app.poll_link_preview(false, Duration::ZERO);
    nav.app
        .link_preview
        .as_mut()
        .unwrap()
        .preview
        .settle_for_test();
    assert!(
        nav.app
            .link_preview
            .as_ref()
            .unwrap()
            .preview
            .displayed_target()
            .is_some()
    );
}

#[test]
fn companion_click_transfers_another_file_with_its_proved_column() {
    let root = std::env::temp_dir().join(format!("pere-link-click-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let origin = root.join("origin.org");
    let target = root.join("target.org");
    let source = "#+STARTUP: showall\n* Origin\n[[file:target.org][go]]\n";
    let destination = "#+STARTUP: showall\n* Target\nTARGET BODY\n";
    std::fs::write(&origin, source).unwrap();
    std::fs::write(&target, destination).unwrap();
    let document = OutlineDocument::from_source(crate::mode::mode_for(&origin), source, &origin);
    let app = App::from_test_document(&document, &origin, 100, 30);
    let mut nav = super::super::navigation::Navigation::new(app, None, false, origin.clone());
    let app = &mut nav.app;
    app.set_point_row(app.link_hits()[0].row);
    app.toggle_link_preview();
    app.poll_link_preview(false, Duration::ZERO);
    app.reflow(100, 30);
    app.poll_link_preview(false, Duration::ZERO);
    app.link_preview.as_mut().unwrap().preview.settle_for_test();
    app.poll_link_preview(false, Duration::ZERO);
    let layout = app.frame_layout();
    let rect = layout.link_preview.unwrap();
    let mut canvas = Canvas::new(100, 30);
    app.link_preview
        .as_mut()
        .unwrap()
        .draw(&mut canvas, layout, rect)
        .unwrap();
    let row = (rect.y..rect.y + rect.height)
        .find(|&row| canvas.row_text(row).contains("TARGET BODY"))
        .unwrap();
    let column = canvas
        .row_text(row)
        .split_once("TARGET BODY")
        .unwrap()
        .0
        .chars()
        .count()
        + 7;
    let owner = nav
        .displayed_identity
        .as_ref()
        .unwrap()
        .runtime()
        .unwrap()
        .buffer;
    nav.app
        .link_preview
        .as_mut()
        .unwrap()
        .stage_paint(owner, layout);
    nav.app.link_preview.as_mut().unwrap().commit_paint(Some(1));
    assert!(
        !nav.open_link_preview_point(
            owner,
            super::super::keymap::Command::PreviewOpenPoint,
            row,
            column,
            Some(0),
            (100, 30),
        )
        .unwrap()
    );
    assert_eq!(nav.current_path, origin);
    assert!(
        nav.open_link_preview_point(
            owner,
            super::super::keymap::Command::PreviewOpenPoint,
            row,
            column,
            Some(1),
            (100, 30),
        )
        .unwrap()
    );
    assert_eq!(nav.current_path, target);
    assert_eq!(
        nav.location()
            .source_mark()
            .exact
            .unwrap()
            .literal()
            .unwrap()
            .byte(),
        destination.find("TARGET BODY").unwrap() + 7
    );
    let visit = nav.bury_buffer(100, 30).unwrap();
    nav.finish_visit_for_test(visit, 100, 30);
    assert_eq!(nav.current_path, origin);
    assert!(nav.app.link_preview.is_some());
    assert!(nav.app.link_preview.as_ref().unwrap().offset.is_none());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn scrolled_companion_click_lands_on_the_wrapped_org_row() {
    let marker = "WRAPPED_CLICK_COLUMN";
    let source = "#+STARTUP: showall\n* Origin\n[[file:target.org][go]]\n";
    let destination = format!(
        "#+STARTUP: showall\n* Target\n{}",
        (0..45)
            .map(|index| if index == 34 {
                format!("- ROW {index:03} {}{marker}\n", "prefix ".repeat(12))
            } else {
                format!("- ROW {index:03} plain\n")
            })
            .collect::<String>()
    );
    let fixture = crate::test_fixtures::FixtureDir::new(&[
        ("origin.org", source.as_bytes()),
        ("target.org", destination.as_bytes()),
    ]);
    let origin = fixture.path().join("origin.org");
    let target = fixture.path().join("target.org");
    let document = OutlineDocument::from_source(crate::mode::mode_for(&origin), source, &origin);
    let app = App::from_test_document(&document, &origin, 100, 30);
    let mut nav = super::super::navigation::Navigation::new(app, None, false, origin.clone());
    let app = &mut nav.app;
    app.set_point_row(app.link_hits()[0].row);
    app.toggle_link_preview();
    app.poll_link_preview(false, Duration::ZERO);
    app.reflow(100, 30);
    app.poll_link_preview(false, Duration::ZERO);
    app.link_preview.as_mut().unwrap().preview.settle_for_test();
    app.poll_link_preview(false, Duration::ZERO);
    let owner = nav
        .displayed_identity
        .as_ref()
        .unwrap()
        .runtime()
        .unwrap()
        .buffer;
    let layout = nav.app.frame_layout();
    let rect = layout.link_preview.unwrap();
    let body = Companion::provider_layout(layout, rect).rects.body;
    // Paint and commit the companion as the presenter would, so each wheel
    // step and the click are proved against the frame on screen.
    let present = |nav: &mut super::super::navigation::Navigation, serial: u64| {
        let companion = nav.app.link_preview.as_mut().unwrap();
        companion.preview.settle_for_test();
        let mut canvas = Canvas::new(100, 30);
        companion.draw(&mut canvas, layout, rect).unwrap();
        companion.stage_paint(owner, layout);
        companion.commit_paint(Some(serial));
        canvas
    };
    let mut serial = 1;
    let mut canvas = present(&mut nav, serial);
    while !(body.y..body.y + body.height).any(|row| canvas.row_text(row).contains(marker)) {
        assert!(serial < 80, "wrapped row scrolled into the companion");
        nav.app
            .link_preview
            .as_mut()
            .unwrap()
            .scroll(
                owner,
                super::super::keymap::Command::PreviewScrollDown,
                body.y,
                body.x + 2,
                Some(serial),
            )
            .unwrap();
        serial += 1;
        canvas = present(&mut nav, serial);
    }
    assert!(serial > 2, "fixture needs the companion scrolled");
    let row = (body.y..body.y + body.height)
        .find(|&row| canvas.row_text(row).contains(marker))
        .unwrap();
    let column = canvas
        .row_text(row)
        .split_once(marker)
        .unwrap()
        .0
        .chars()
        .count()
        + 8;
    assert!(
        nav.open_link_preview_point(
            owner,
            super::super::keymap::Command::PreviewOpenPoint,
            row,
            column,
            Some(serial),
            (100, 30),
        )
        .unwrap()
    );
    assert_eq!(nav.current_path, target);
    assert_eq!(
        nav.location()
            .source_mark()
            .exact
            .unwrap()
            .literal()
            .unwrap()
            .byte(),
        destination.find(marker).unwrap() + 8
    );
    assert!(
        nav.app.view.plain_row(nav.app.cursor).contains(marker),
        "point row shows the clicked column"
    );
}

#[test]
fn long_prefix_keeps_visual_row_intent_through_reflow() {
    let path = std::path::Path::new("preview.org");
    let source = format!(
        "#+STARTUP: showall\n* Origin\n{} [[*Alpha][alpha]]\n\n* Alpha\nAlpha body\n",
        "prefix ".repeat(9)
    );
    let resource = crate::resource::ResourceData::from_file(source.into_bytes(), None, path);
    let document =
        OutlineDocument::from_resource(crate::mode::mode_for(path), resource, path).unwrap();
    let mut app = App::from_test_document(&document, path, 160, 30);
    app.set_point_row(app.link_hits()[0].row);
    assert_eq!(app.preview_link(false).unwrap().target, "*Alpha");
    let point = app.source_point().cloned();
    app.toggle_link_preview();
    app.poll_link_preview(false, Duration::ZERO);
    assert!(app.link_preview_min_columns > 40);
    assert!(app.reflow_pending());
    let minimum = app.link_preview_min_columns;
    for _ in 0..3 {
        app.poll_link_preview(false, Duration::ZERO);
        assert_eq!(app.link_preview_min_columns, minimum);
        assert!(app.frame_layout().link_preview.is_some());
    }
    for _ in 0..3 {
        app.reflow(160, 30);
        app.poll_link_preview(false, Duration::ZERO);
        assert_eq!(app.source_point(), point.as_ref());
        assert_eq!(app.preview_link(false).unwrap().target, "*Alpha");
        assert!(app.frame_layout().link_preview.is_some());
        assert!(!app.reflow_pending());
    }
}

#[test]
fn provisional_viewport_preserves_selection_and_cover_suspends_it() {
    let mut app = linked();
    app.set_point_row(app.link_hits()[0].row);
    app.toggle_link_preview();
    app.poll_link_preview(false, Duration::ZERO);
    app.reflow(100, 30);
    app.poll_link_preview(false, Duration::ZERO);
    let offset = app.link_preview.as_ref().unwrap().offset.clone();
    app.viewport_preview = Some(super::super::ViewportPreview {
        lines: Vec::new(),
        source_lines: Vec::new(),
        code_blocks: Vec::new(),
        code_work: Default::default(),
        highlighted_code: Vec::new(),
        source_start: 0,
        first_line: 1,
        point: None,
        source_end: 0,
        render_width: 40,
        cursor: 0,
        top: 0,
        wheel_scrolled: false,
        point_first: false,
        header_end: None,
        meta_points: Vec::new(),
        projection: Default::default(),
    });
    assert!(app.preview_link(false).is_none());
    app.poll_link_preview(false, Duration::ZERO);
    assert_eq!(app.link_preview.as_ref().unwrap().offset, offset);
    assert_eq!(app.link_preview_space, LinkPreviewSpace::RightOrAbove);
    app.poll_link_preview(true, Duration::ZERO);
    assert!(!app.link_preview.as_ref().unwrap().visible);
    assert_eq!(app.link_preview.as_ref().unwrap().offset, offset);
    app.viewport_preview = None;
    app.poll_link_preview(false, Duration::ZERO);
    assert!(app.link_preview.as_ref().unwrap().visible);
}

#[test]
fn replaced_origin_cancels_prepared_target_while_host_projection_is_pending() {
    use super::super::{
        navigation::{Buffer, BufferKey},
        preview::{PreparationIdentity, Request, TargetPreparation},
    };
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    };

    struct PreparedUntilCancelled {
        inner: Arc<dyn TargetPreparation>,
        prepared: mpsc::Sender<()>,
        cancelled: Arc<AtomicBool>,
    }
    impl TargetPreparation for PreparedUntilCancelled {
        fn identity(&self) -> PreparationIdentity {
            self.inner.identity()
        }
        fn loaded_key(&self, request: &Request, buffer: &Buffer) -> BufferKey {
            self.inner.loaded_key(request, buffer)
        }
        fn prepare(
            &self,
            permit: &crate::worker::WorkerPermit,
            request: &Request,
        ) -> Result<Buffer, String> {
            // The old snapshot is fully prepared, but publication waits
            // until the owner has had a chance to revoke its request.
            let buffer = self.inner.prepare(permit, request)?;
            self.prepared.send(()).map_err(|error| error.to_string())?;
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            loop {
                if let Err(error) = permit.check() {
                    self.cancelled.store(true, Ordering::Release);
                    return Err(error);
                }
                if std::time::Instant::now() >= deadline {
                    return Ok(buffer);
                }
                std::thread::yield_now();
            }
        }
    }

    let mut app = linked();
    app.set_point_row(app.link_hits()[0].row);
    app.toggle_link_preview();
    app.poll_link_preview(false, Duration::ZERO);
    app.reflow(100, 30);
    hover_first_link(&mut app, 0);
    assert!(app.link_preview.as_ref().unwrap().retained_hover.is_some());
    let layout = app.frame_layout();
    let rect = layout.link_preview.unwrap();
    let cancelled = Arc::new(AtomicBool::new(false));
    let (prepared, ready) = mpsc::channel();
    let companion = app.link_preview.as_mut().unwrap();
    companion.preview.clear();
    let target = companion.selected.as_mut().unwrap();
    target.preparation = Some(Arc::new(PreparedUntilCancelled {
        inner: target.preparation.as_ref().unwrap().clone(),
        prepared,
        cancelled: cancelled.clone(),
    }));
    let inset = super::super::window::InsetWindow::new(rect);
    companion
        .preview
        .select(target.clone(), inset.fit.width, inset.fit.height);
    ready.recv_timeout(Duration::from_secs(2)).unwrap();
    let mut canvas = Canvas::new(100, 30);
    companion.draw(&mut canvas, layout, rect).unwrap();
    let provider = inset.layout(layout);
    for row in provider.rects.total.y..provider.rects.total.y + provider.rects.total.height {
        assert!(
            canvas
                .row_text(row)
                .chars()
                .skip(provider.rects.total.x)
                .take(provider.rects.total.width)
                .all(char::is_whitespace)
        );
    }
    assert!(companion.preview.displayed_target().is_none());
    let old_revision = companion.revision.clone();
    app.buffer
        .replace_prepared_document_for_test(OutlineDocument::from_source(
            app.buffer.prepared_document().mode(),
            "* Replacement\nUnlinked body\n",
            app.buffer.path(),
        ));
    app.rendered_width = usize::MAX;
    assert!(app.reflow_pending());
    app.poll_link_preview(false, Duration::ZERO);
    let companion = app.link_preview.as_ref().unwrap();
    assert_eq!(companion.revision, old_revision);
    assert!(companion.retained_hover.is_none());
    assert!(!companion.hover_retention_armed);
    assert!(!companion.visible);
    assert!(!companion.preview.waiting());
    assert!(companion.preview.displayed_target().is_none());
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while !cancelled.load(Ordering::Acquire) {
        assert!(
            std::time::Instant::now() < deadline,
            "obsolete origin load was not cancelled"
        );
        std::thread::yield_now();
    }
    for _ in 0..3 {
        app.poll_link_preview(false, Duration::ZERO);
        assert!(
            app.link_preview
                .as_ref()
                .unwrap()
                .preview
                .displayed_target()
                .is_none()
        );
    }
}

/// A replacement origin that no longer draws the selected link keeps the
/// last complete preview shown (`decision-no-loading-states`) and sends no
/// request that could only fail.
#[test]
fn replacing_origin_without_links_keeps_retained_provider() {
    let mut app = linked();
    app.set_point_row(app.link_hits()[0].row);
    app.toggle_link_preview();
    app.poll_link_preview(false, Duration::ZERO);
    app.reflow(100, 30);
    app.poll_link_preview(false, Duration::ZERO);
    app.link_preview.as_mut().unwrap().preview.settle_for_test();
    assert!(
        app.link_preview
            .as_ref()
            .unwrap()
            .preview
            .displayed_target()
            .is_some()
    );
    let replacement = OutlineDocument::from_source(
        app.buffer.prepared_document().mode(),
        "* Replacement\nUnlinked body\n",
        app.buffer.path(),
    );
    let rect = app.frame_layout().link_preview;
    let path = app.buffer.path().to_path_buf();
    let companion = app.link_preview.as_mut().unwrap();
    let generation = companion.generation;
    companion.update(
        &replacement,
        None,
        |_| None,
        (&path, &None),
        rect,
        Duration::ZERO,
    );
    assert_eq!(
        companion.generation, generation,
        "a link the new revision does not draw is not requested"
    );
    assert!(companion.selected.is_some());
    assert!(companion.preview.displayed_target().is_some());
    assert!(app.frame_layout().link_preview.is_some());
}

#[test]
fn explicit_layout_epoch_reports_minimum_shrink() {
    let mut app = linked();
    app.set_point_row(app.link_hits()[0].row);
    app.toggle_link_preview();
    app.poll_link_preview(false, Duration::ZERO);
    app.reflow(100, 30);
    app.poll_link_preview(false, Duration::ZERO);
    app.link_preview_min_columns = 70;
    app.buffer.shared_state().set_fill_column(Some(60));
    app.reflow(100, 30);
    assert!(app.poll_link_preview(false, Duration::ZERO));
    assert_eq!(app.link_preview_min_columns, 40);
    assert_eq!(app.link_preview_space, LinkPreviewSpace::RightOrAbove);
}

#[test]
fn phone_companion_yields_to_cover_and_search_then_restores() {
    let mut app = linked();
    app.reflow(54, 30);
    app.set_point_row(app.link_hits()[0].row);
    let point = app.source_point().cloned();
    app.toggle_link_preview();
    app.poll_link_preview(false, Duration::ZERO);
    let layout = app.frame_layout();
    let preview = layout.link_preview.unwrap();
    assert!(preview.y + preview.height <= layout.rects.header.y);
    assert_eq!(app.source_point(), point.as_ref());
    let target = app.link_preview.as_ref().unwrap().offset.clone();
    app.poll_link_preview(true, Duration::ZERO);
    assert!(app.frame_layout().link_preview.is_none());
    assert!(!app.link_preview.as_ref().unwrap().visible);
    app.poll_link_preview(false, Duration::ZERO);
    assert!(app.frame_layout().link_preview.is_some());
    assert_eq!(app.link_preview.as_ref().unwrap().offset, target);
    app.start_search(1);
    app.poll_link_preview(false, Duration::ZERO);
    assert!(app.frame_layout().link_preview.is_none());
    assert!(!app.link_preview.as_ref().unwrap().visible);
    app.cancel_search();
    app.poll_link_preview(false, Duration::ZERO);
    assert!(app.frame_layout().link_preview.is_some());
    assert_eq!(app.source_point(), point.as_ref());
    app.reflow(54, 7);
    app.poll_link_preview(false, Duration::ZERO);
    assert!(app.frame_layout().link_preview.is_none());
    app.reflow(54, 30);
    app.poll_link_preview(false, Duration::ZERO);
    assert!(app.frame_layout().link_preview.is_some());
}

#[test]
fn unrelated_frames_do_not_admit_hover_preview_work() {
    let mut app = linked();
    app.toggle_link_preview();
    app.poll_link_preview(false, Duration::ZERO);
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..64 {
            assert!(!app.take_hover_preview_pending());
        }
    });
    assert_eq!(allocations, 0);
    assert!(app.reflow_pending());
    app.arm_hover_preview();
    assert!(!app.take_hover_preview_pending());
    app.reflow(100, 30);
    assert!(app.take_hover_preview_pending());
    assert!(!app.take_hover_preview_pending());
}

#[test]
fn point_precedes_first_displayed_link_without_hover() {
    let mut app = linked();
    let row = app.link_hits()[0].row;
    app.set_point_row(row);
    assert_eq!(app.preview_link(false).unwrap().target, "*Alpha");
    let byte = app.source.find("*Beta][beta]").unwrap();
    app.point = app
        .buffer
        .prepared_document()
        .position(byte, Affinity::Before);
    assert_eq!(app.preview_link(false).unwrap().target, "*Beta");
    let hit = app.view.links_on(row).first().unwrap();
    app.hovered_link = Some((row, hit.start, hit.end));
    assert_eq!(app.preview_link(false).unwrap().target, "*Beta");
    assert_eq!(app.preview_link(true).unwrap().target, "*Alpha");
}
#[test]
fn hover_retains_selection_until_same_row_point_movement() {
    let mut app = linked();
    let row = app.link_hits()[0].row;
    app.set_point_row(row);
    app.toggle_link_preview();
    app.poll_link_preview(false, Duration::ZERO);
    app.reflow(100, 30);
    let byte = app.source.find("*Beta][beta]").unwrap();
    app.point = app
        .buffer
        .prepared_document()
        .position(byte, Affinity::Before);
    app.poll_link_preview(false, Duration::ZERO);
    let point = app.source_point().cloned();
    let beta = app.link_preview.as_ref().unwrap().offset.clone();
    let hit = app.view.links_on(row).first().unwrap();
    app.hovered_link = Some((row, hit.start, hit.end));
    app.poll_link_preview(false, Duration::ZERO);
    assert_ne!(app.link_preview.as_ref().unwrap().offset, beta);
    assert_eq!(app.source_point(), point.as_ref());
    let alpha = app.link_preview.as_ref().unwrap().offset.clone();
    app.hovered_link = None;
    app.poll_link_preview(false, Duration::ZERO);
    assert_eq!(app.link_preview.as_ref().unwrap().offset, alpha);
    assert_eq!(app.source_point(), point.as_ref());
    mark_state::jump(&mut app, |app| {
        app.point = app
            .buffer
            .prepared_document()
            .position(byte + 1, Affinity::Before);
    });
    app.poll_link_preview(false, Duration::ZERO);
    assert_eq!(app.link_preview.as_ref().unwrap().offset, beta);
    assert!(app.link_preview.as_ref().unwrap().retained_hover.is_none());
}

fn hover_nth(app: &mut App, row: usize, nth: usize) {
    let hit = app.view.links_on(row)[nth];
    app.hovered_link = Some((hit.row, hit.start, hit.end));
    app.poll_link_preview(false, Duration::ZERO);
}

fn leave_link(app: &mut App) {
    app.hovered_link = None;
    app.poll_link_preview(false, Duration::ZERO);
}

/// Hover link `nth` on the first link row, then leave it.
fn hover_first_link(app: &mut App, nth: usize) {
    let row = app.link_hits()[0].row;
    hover_nth(app, row, nth);
    leave_link(app);
}
#[test]
fn successive_hovered_links_replace_retention_with_and_without_departure() {
    let mut app = linked();
    let row = app.link_hits()[0].row;
    app.set_point_row(row);
    app.toggle_link_preview();
    app.poll_link_preview(false, Duration::ZERO);
    app.reflow(100, 30);
    hover_first_link(&mut app, 0);
    let alpha = app.link_preview.as_ref().unwrap().offset.clone();
    let row = app.link_hits()[0].row;
    hover_nth(&mut app, row, 1);
    let beta = app.link_preview.as_ref().unwrap().offset.clone();
    assert_ne!(alpha, beta);
    app.hovered_link = None;
    app.poll_link_preview(false, Duration::ZERO);
    assert_eq!(app.link_preview.as_ref().unwrap().offset, beta);
    hover_first_link(&mut app, 0);
    assert_eq!(app.link_preview.as_ref().unwrap().offset, alpha);
    let row = app.link_hits()[0].row;
    hover_nth(&mut app, row, 1);
    hover_first_link(&mut app, 0);
    assert_eq!(app.link_preview.as_ref().unwrap().offset, alpha);
}

#[test]
fn retained_hover_survives_unlinked_row_reflow_and_releases_on_linked_row() {
    for width in [100, 54] {
        let mut app = linked();
        app.reflow(width, 30);
        let row = app.link_hits()[0].row;
        app.set_point_row(row);
        app.toggle_link_preview();
        app.poll_link_preview(false, Duration::ZERO);
        app.reflow(width, 30);
        let beta = app.source.find("*Beta][beta]").unwrap();
        app.point = app
            .buffer
            .prepared_document()
            .position(beta, Affinity::Before);
        app.poll_link_preview(false, Duration::ZERO);
        hover_first_link(&mut app, 0);
        let alpha = app.link_preview.as_ref().unwrap().offset.clone();
        let plain = app
            .view
            .plain_rows()
            .position(|row| row.contains("plain row"))
            .unwrap();
        mark_state::jump(&mut app, |app| app.set_point_row(plain));
        app.poll_link_preview(false, Duration::ZERO);
        assert_eq!(app.link_preview.as_ref().unwrap().offset, alpha);
        assert!(app.link_preview.as_ref().unwrap().retained_hover.is_some());
        app.reflow(width + 1, 30);
        app.poll_link_preview(false, Duration::ZERO);
        assert!(app.link_preview.as_ref().unwrap().retained_hover.is_some());
        mark_state::jump(&mut app, |app| app.set_point_row(app.link_hits()[0].row));
        app.poll_link_preview(false, Duration::ZERO);
        assert!(app.link_preview.as_ref().unwrap().retained_hover.is_none());
        assert_eq!(app.preview_link(false).unwrap().target, "*Alpha");
    }
}
#[test]
fn wrapped_unlinked_row_retains_hover_until_movement_within_that_row() {
    for width in [100, 54] {
        let source = format!(
            "#+STARTUP: showall\n* Origin\n[[*Alpha][alpha]] then [[*Beta][beta]] {}\n\n* Alpha\nAlpha body\n* Beta\nBeta body\n",
            "unlinked continuation ".repeat(12)
        );
        let path = std::path::Path::new("wrapped.org");
        let document = OutlineDocument::from_source(crate::mode::mode_for(path), &source, path);
        let mut app = App::from_test_document(&document, path, width, 30);
        app.set_point_row(app.link_hits()[0].row);
        app.toggle_link_preview();
        app.poll_link_preview(false, Duration::ZERO);
        app.reflow(width, 30);
        hover_first_link(&mut app, 1);
        let selected = app.link_preview.as_ref().unwrap().offset.clone();
        let continuation = app.link_hits()[0].row + 1;
        assert!(app.view.links_on(continuation).is_empty());
        mark_state::jump(&mut app, |app| app.set_point_row(continuation));
        app.poll_link_preview(false, Duration::ZERO);
        assert_eq!(app.link_preview.as_ref().unwrap().offset, selected);
        assert!(app.link_preview.as_ref().unwrap().retained_hover.is_some());
        let byte = app.source_point().unwrap().byte();
        mark_state::jump(&mut app, |app| {
            app.point = app
                .buffer
                .prepared_document()
                .position(byte + 1, Affinity::Before);
        });
        app.poll_link_preview(false, Duration::ZERO);
        assert!(app.link_preview.as_ref().unwrap().retained_hover.is_none());
    }
}

#[test]
fn paging_retains_hover_on_unlinked_rows_and_releases_on_linked_rows() {
    for width in [100, 54] {
        let mut prototype = linked();
        prototype.set_point_row(prototype.link_hits()[0].row);
        prototype.reflow(width, 30);
        prototype.toggle_link_preview();
        prototype.poll_link_preview(false, Duration::ZERO);
        prototype.reflow(width, 30);
        let half = crate::tui::motion::half_page(prototype.viewport_height());
        let mut source =
            "#+STARTUP: showall\n* Origin\n- [[*Alpha][alpha]] then [[*Beta][beta]]\n".to_owned();
        for index in 1..=half * 2 {
            if index == half * 2 {
                source.push_str("- [[*Gamma][gamma]]\n");
            } else {
                source.push_str(&format!("- plain row {index}\n"));
            }
        }
        source.push_str("\n* Alpha\nAlpha body\n* Beta\nBeta body\n* Gamma\nGamma body\n");
        let path = std::path::Path::new("paging.org");
        let mut app = App::new(&source, path, width, 30);
        app.set_point_row(app.link_hits()[0].row);
        app.toggle_link_preview();
        app.poll_link_preview(false, Duration::ZERO);
        app.reflow(width, 30);
        app.poll_link_preview(false, Duration::ZERO);
        assert_eq!(crate::tui::motion::half_page(app.viewport_height()), half);
        let row = app.cursor;
        hover_nth(&mut app, row, 1);
        leave_link(&mut app);
        let beta = app.link_preview.as_ref().unwrap().offset.clone();
        app.apply_move(crate::tui::motion::Move::HalfPages(1));
        assert!(app.preview_link(false).is_none());
        app.poll_link_preview(false, Duration::ZERO);
        assert_eq!(app.link_preview.as_ref().unwrap().offset, beta);
        assert!(app.link_preview.as_ref().unwrap().retained_hover.is_some());
        app.apply_scroll_burst(crate::tui::ScrollBurst::Page(1), half as isize);
        assert_eq!(app.preview_link(false).unwrap().target, "*Gamma");
        app.poll_link_preview(false, Duration::ZERO);
        assert!(app.link_preview.as_ref().unwrap().retained_hover.is_none());
    }
}

#[test]
fn same_source_byte_cell_movement_releases_retained_hover() {
    use crate::tui::{
        cursor_tests,
        motion::{CursorWindow, VisualPoint},
    };
    let source = "#+STARTUP: showall\n* Origin\na界\t [[*Alpha][alpha]] then [[*Beta][beta]]\n\n* Alpha\nAlpha body\n* Beta\nBeta body\n";
    let path = std::path::Path::new("cells.org");
    let mut nav = Navigation::new(
        App::new(source, path, 100, 30),
        None,
        false,
        path.to_owned(),
    );
    nav.app.set_point_row(nav.app.link_hits()[0].row);
    nav.app.point = nav
        .app
        .buffer
        .prepared_document()
        .position(source.find('界').unwrap(), Affinity::Before);
    nav.app.toggle_link_preview();
    nav.app.poll_link_preview(false, Duration::ZERO);
    nav.app.reflow(100, 30);
    nav.app.poll_link_preview(false, Duration::ZERO);
    let (canvas, witness) = cursor_tests::present(&mut nav, 100);
    let start = cursor_tests::at(&canvas, &witness, source.find('界').unwrap());
    let hit = nav.app.view.links_on(nav.app.cursor).get(1).unwrap();
    nav.app.hovered_link = Some((hit.row, hit.start, hit.end));
    nav.app.poll_link_preview(false, Duration::ZERO);
    nav.app.hovered_link = None;
    nav.app.poll_link_preview(false, Duration::ZERO);
    assert!(
        nav.app
            .link_preview
            .as_ref()
            .unwrap()
            .retained_hover
            .is_some()
    );
    let moved = cursor_tests::step(
        &canvas,
        &witness,
        start,
        crate::tui::cursor_motion::CursorCommand::ForwardCell,
    );
    assert_eq!(moved.target.hit, start.target.hit);
    let point = VisualPoint {
        witness,
        target: moved.target,
        goal_column: None,
    };
    let changed =
        crate::tui::cursor_dispatch::point_changes_cell(&nav.app, &canvas.positions, &point);
    assert!(changed);
    crate::tui::cursor_dispatch::install_stop(&mut nav.app, point, changed);
    assert_eq!(nav.app.character_hit(), Some(start.target.hit));
    nav.app.poll_link_preview(false, Duration::ZERO);
    assert!(
        nav.app
            .link_preview
            .as_ref()
            .unwrap()
            .retained_hover
            .is_none()
    );
    assert_eq!(nav.app.preview_link(false).unwrap().target, "*Alpha");
}

#[test]
fn projection_point_changes_and_noop_intent_do_not_release_hover() {
    let mut app = linked();
    app.set_point_row(app.link_hits()[0].row);
    app.toggle_link_preview();
    app.poll_link_preview(false, Duration::ZERO);
    app.reflow(100, 30);
    hover_first_link(&mut app, 0);
    let plain = app
        .view
        .plain_rows()
        .position(|row| row.contains("plain row"))
        .unwrap();
    // Visibility reconciliation installs a proved proxy without motion intent.
    app.set_point_row(plain);
    app.poll_link_preview(false, Duration::ZERO);
    assert!(app.link_preview.as_ref().unwrap().retained_hover.is_some());
    mark_state::jump(&mut app, |app| app.set_point_row(app.cursor));
    app.poll_link_preview(false, Duration::ZERO);
    assert!(app.link_preview.as_ref().unwrap().retained_hover.is_some());
}

#[test]
fn cold_hover_does_not_arm_retention_and_disable_discards_it() {
    let mut app = linked();
    app.toggle_link_preview();
    app.poll_link_preview(false, Duration::ZERO);
    app.reflow(100, 30);
    hover_first_link(&mut app, 0);
    assert!(app.link_preview.as_ref().unwrap().retained_hover.is_none());
    app.set_point_row(app.link_hits()[0].row);
    app.poll_link_preview(false, Duration::ZERO);
    hover_first_link(&mut app, 0);
    assert!(app.link_preview.as_ref().unwrap().retained_hover.is_some());
    app.toggle_link_preview();
    app.toggle_link_preview();
    assert!(app.link_preview.as_ref().unwrap().retained_hover.is_none());
}

#[test]
fn unchanged_selection_and_companion_paint_allocate_nothing() {
    let mut navigation = super::super::navigation::Navigation::new(
        linked(),
        None,
        false,
        std::path::PathBuf::from("preview.org"),
    );
    let owner = navigation
        .displayed_identity
        .as_ref()
        .unwrap()
        .runtime()
        .unwrap()
        .buffer;
    let app = &mut navigation.app;
    let row = app.link_hits()[0].row;
    app.set_point_row(row);
    app.toggle_link_preview();
    app.poll_link_preview(false, Duration::ZERO);
    app.reflow(100, 30);
    app.poll_link_preview(false, Duration::ZERO);
    hover_first_link(app, 0);
    app.link_preview.as_mut().unwrap().preview.settle_for_test();
    app.poll_link_preview(false, Duration::ZERO);
    let companion = app.link_preview.as_mut().unwrap();
    let selected = companion.selected.as_ref().unwrap().clone();
    assert!(companion.preview.ready_for(&selected));
    let layout = app.frame_layout();
    let rect = layout.link_preview.unwrap();
    let mut canvas = Canvas::new(100, 30);
    // The warm fixture measures the settled preview, not an in-flight pulse.
    app.link_preview
        .as_mut()
        .unwrap()
        .preview
        .expire_document_pulse_for_test();
    assert!(!app.poll_link_preview(false, Duration::ZERO));
    app.link_preview
        .as_mut()
        .unwrap()
        .draw(&mut canvas, layout, rect)
        .unwrap();
    super::super::window::WindowPaint::stage_auxiliary_paint(app, owner, layout);
    super::super::window::WindowPaint::commit_auxiliary_paint(
        app,
        Some(1),
        Some(std::time::Instant::now()),
    );
    let mut measure = |app: &mut App, label: &str| {
        let snapshot = |app: &App| {
            app.link_preview
                .as_ref()
                .unwrap()
                .preview
                .work_snapshot_for_test()
        };
        for frame in 0..20 {
            let before_poll = snapshot(app);
            if frame == 0 {
                println!("{label} producers at start: {before_poll:?}");
            }
            let (changed, poll) = crate::alloc_count::count_allocations(|| {
                app.poll_link_preview(false, Duration::ZERO)
            });
            let before_draw = snapshot(app);
            let (drawn, draw) = crate::alloc_count::count_allocations(|| {
                app.link_preview
                    .as_mut()
                    .unwrap()
                    .draw(&mut canvas, layout, rect)
            });
            let before_stage = snapshot(app);
            let (_, stage) = crate::alloc_count::count_allocations(|| {
                super::super::window::WindowPaint::stage_auxiliary_paint(app, owner, layout);
            });
            let before_commit = snapshot(app);
            let (_, commit) = crate::alloc_count::count_allocations(|| {
                super::super::window::WindowPaint::commit_auxiliary_paint(
                    app,
                    Some(1),
                    Some(std::time::Instant::now()),
                );
            });
            let allocations = [poll, draw, stage, commit];
            if changed || drawn.is_err() || allocations != [0; 4] {
                let after = snapshot(app);
                panic!(
                    "{label} frame {frame}: changed={changed} draw={drawn:?} \
                     poll/draw/stage/commit allocations={allocations:?}; \
                     before poll={before_poll:?}; before draw={before_draw:?}; \
                     before stage={before_stage:?}; before commit={before_commit:?}; after={after:?}"
                );
            }
        }
    };
    measure(app, "unchanged selection");
    let plain = app
        .view
        .plain_rows()
        .position(|row| row.contains("plain row"))
        .unwrap();
    app.set_point_row(plain);
    app.poll_link_preview(false, Duration::ZERO);
    assert!(app.link_preview.as_ref().unwrap().retained_hover.is_some());
    measure(app, "retained hover");
}
#[test]
fn same_origin_links_reuse_preparation_identity_and_cached_provider() {
    let mut app = linked();
    let raw = app.source.replace("[[*Beta][beta]]", "[[*Alpha][beta]]");
    let resource =
        crate::resource::ResourceData::from_file(raw.as_bytes().to_vec(), None, app.buffer.path());
    let document = OutlineDocument::from_resource(
        crate::mode::mode_for(app.buffer.path()),
        resource,
        app.buffer.path(),
    )
    .unwrap();
    app = App::from_test_document(&document, app.buffer.path(), 100, 30);
    let row = app.link_hits()[0].row;
    app.set_point_row(row);
    app.toggle_link_preview();
    app.poll_link_preview(false, Duration::ZERO);
    app.reflow(100, 30);
    app.poll_link_preview(false, Duration::ZERO);
    app.link_preview.as_mut().unwrap().preview.settle_for_test();
    let identity = app
        .link_preview
        .as_ref()
        .unwrap()
        .selected
        .as_ref()
        .unwrap()
        .preparation
        .as_ref()
        .unwrap()
        .identity();
    let byte = app.source.rfind("*Alpha][beta]").unwrap();
    app.point = app
        .buffer
        .prepared_document()
        .position(byte, Affinity::Before);
    app.poll_link_preview(false, Duration::ZERO);
    assert_eq!(
        app.link_preview
            .as_ref()
            .unwrap()
            .selected
            .as_ref()
            .unwrap()
            .preparation
            .as_ref()
            .unwrap()
            .identity(),
        identity
    );
    assert!(!app.link_preview_waiting());
}

#[test]
fn no_target_retains_preview_until_mode_is_disabled() {
    let mut app = linked();
    app.set_point_row(app.link_hits()[0].row);
    let point = app.source_point().cloned();
    let folds = app.folded.clone();
    app.toggle_link_preview();
    app.poll_link_preview(false, Duration::ZERO);
    assert!(app.frame_layout().link_preview.is_some());
    assert_eq!(app.source_point(), point.as_ref());
    assert_eq!(app.folded, folds);
    app.reflow(100, 30);
    app.link_preview.as_mut().unwrap().preview.settle_for_test();
    let shown = app
        .link_preview
        .as_ref()
        .unwrap()
        .preview
        .displayed_target()
        .unwrap()
        .clone();
    let plain_row = app
        .view
        .plain_rows()
        .position(|line| line.contains("plain row"))
        .unwrap();
    app.set_point_row(plain_row);
    app.poll_link_preview(false, Duration::ZERO);
    assert!(app.frame_layout().link_preview.is_some());
    let companion = app.link_preview.as_ref().unwrap();
    assert_eq!(
        companion
            .preview
            .displayed_target()
            .unwrap()
            .preparation
            .as_ref()
            .unwrap()
            .identity(),
        shown.preparation.as_ref().unwrap().identity()
    );
    assert!(!companion.preview.waiting());
    app.toggle_link_preview();
    assert!(app.link_preview.is_none());
}

fn card_with_groups() -> App {
    card_view(std::path::Path::new("notes/C1/index.org"), "C2, C3", 100).1
}
/// Card C1 at `path` whose `Groups:` row lists `groups`, with its document.
fn card_view(path: &std::path::Path, groups: &str, width: usize) -> (OutlineDocument, App) {
    let source = format!(
        "#+TITLE: Card\n* COMMENT meta\n:PROPERTIES:\n:CARD_ID: C1\n:GROUPS: {groups}\n:END:\n* Body\nbody [[file:x.org][x]]\n"
    );
    let resource = crate::resource::ResourceData::from_file(source.into_bytes(), None, path);
    let document =
        OutlineDocument::from_resource(crate::mode::mode_for(path), resource, path).unwrap();
    let app = App::from_test_document(&document, path, width, 30);
    (document, app)
}
fn owned_fact(target: &str) -> PreviewLink<'_> {
    PreviewLink {
        target,
        anchor: false,
        card: false,
        prepared_offset: 0,
        owned: true,
        minimum_columns: 0,
    }
}
#[test]
fn owned_links_at_one_offset_select_separately() {
    let path = std::path::Path::new("/notes/C1/index.org");
    let document = OutlineDocument::from_source(crate::mode::mode_for(path), "* A\n", path);
    let mut companion = Companion::new();
    let update = |companion: &mut Companion, fact: PreviewLink<'_>| {
        companion.update(
            &document,
            Some(fact),
            |_| None,
            (path, &None),
            None,
            Duration::ZERO,
        );
    };
    update(&mut companion, owned_fact("file:../C2/index.org"));
    let second = companion.generation;
    update(&mut companion, owned_fact("file:../C3/index.org"));
    assert_ne!(companion.generation, second, "C3 gets its own request");
    assert!(
        companion
            .offset
            .as_ref()
            .unwrap()
            .matches(&owned_fact("file:../C3/index.org"))
    );
    assert!(
        !companion
            .offset
            .as_ref()
            .unwrap()
            .matches(&owned_fact("file:../C2/index.org"))
    );
    // The same link again keeps its selection and allocates nothing to say so.
    let generation = companion.generation;
    let same = owned_fact("file:../C3/index.org");
    let key = companion.offset.clone().unwrap();
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..100 {
            std::hint::black_box(key.matches(&same));
        }
    });
    assert_eq!(allocations, 0);
    update(&mut companion, same);
    assert_eq!(companion.generation, generation);
    // A source link at the same offset and with the same text differs
    // from the owned link, in both directions.
    let source_fact = PreviewLink {
        owned: false,
        ..owned_fact("file:../C3/index.org")
    };
    assert!(!key.matches(&source_fact));
    update(&mut companion, source_fact);
    assert!(companion.offset.as_ref().unwrap().owned.is_none());
    assert!(!companion.offset.as_ref().unwrap().matches(&same));
    update(&mut companion, same);
    assert!(companion.offset.as_ref().unwrap().owned.is_some());
}
#[test]
fn hovered_card_ids_replace_each_other_and_survive_reflow() {
    let mut app = card_with_groups();
    let row = groups_row(&app);
    app.set_point_row(app.link_hits().last().unwrap().row);
    app.toggle_link_preview();
    app.poll_link_preview(false, Duration::ZERO);
    app.reflow(100, 30);
    let key = |app: &App| app.link_preview.as_ref().unwrap().offset.clone();
    hover_nth(&mut app, row, 0);
    let second = key(&app);
    let fact = app.preview_link(true).unwrap();
    assert_eq!((fact.target, fact.card, fact.owned), ("C2", true, false));
    hover_nth(&mut app, row, 1);
    let third = key(&app);
    assert_ne!(second, third);
    assert_eq!(app.preview_link(true).unwrap().target, "C3");
    // Leaving the link keeps the retained card ID, by its bytes, through a
    // reflow.
    app.hovered_link = None;
    app.poll_link_preview(false, Duration::ZERO);
    app.reflow(100, 30);
    app.poll_link_preview(false, Duration::ZERO);
    assert_eq!(key(&app), third);
    let retained = app
        .link_preview
        .as_ref()
        .unwrap()
        .retained_hover
        .clone()
        .unwrap();
    let fact = retained.fact(&app).unwrap();
    assert_eq!((fact.target, fact.card, fact.owned), ("C3", true, false));
}

#[test]
fn armed_card_id_hover_retention_polls_without_allocating() {
    let mut app = card_with_groups();
    let row = groups_row(&app);
    app.set_point_row(app.link_hits().last().unwrap().row);
    app.toggle_link_preview();
    let load_gate = app
        .link_preview
        .as_mut()
        .unwrap()
        .preview
        .gate_requests_for_test();
    app.poll_link_preview(false, Duration::ZERO);
    app.reflow(100, 30);
    for nth in [0, 1] {
        hover_nth(&mut app, row, nth);
    }
    app.hovered_link = None;
    app.poll_link_preview(false, Duration::ZERO);
    let companion = app.link_preview.as_ref().unwrap();
    assert!(companion.retained_hover.as_ref().unwrap().card);
    let hit = app.view.links_on(row)[1];
    hover_nth(&mut app, row, 1);
    leave_link(&mut app);
    // Finish the gated cold load before measuring retention polls. Installing
    // its provider may allocate and is a separate transition from retention.
    load_gate
        .0
        .store(true, std::sync::atomic::Ordering::Release);
    let companion = app.link_preview.as_mut().unwrap();
    companion.preview.settle_for_test();
    let selected = companion.selected.as_ref().unwrap();
    assert!(companion.preview.ready_for(selected));
    for stationary_hover in [false, true] {
        app.hovered_link = stationary_hover.then_some((hit.row, hit.start, hit.end));
        app.poll_link_preview(false, Duration::ZERO);
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..20 {
                app.poll_link_preview(false, Duration::ZERO);
            }
        });
        assert_eq!(allocations, 0, "hover held: {stationary_hover}");
    }
}

/// A preview request resolves from the window's spelling, so the same link
/// asks again once the view shows its file under another spelling (window
/// plan, =decision-resource-alias-identity=), and the cache never answers
/// it with the other spelling's target.
#[test]
fn a_new_visit_spelling_requests_the_preview_again() {
    let source = "#+STARTUP: showall\n* Origin\n[[*Alpha][alpha]]\n* Alpha\nAlpha body\n";
    let path = std::path::Path::new("/notes/real/preview.org");
    let mut resource =
        crate::resource::ResourceData::from_file(source.as_bytes().to_vec(), None, path);
    std::sync::Arc::get_mut(&mut resource).unwrap().identity =
        Some(crate::resource::LocalIdentity::new(path.to_owned()));
    let document =
        OutlineDocument::from_resource(crate::mode::mode_for(path), resource, path).unwrap();
    let mut app = App::from_test_document(&document, path, 100, 30);
    let link_row = app.link_hits()[0].row;
    app.set_point_row(link_row);
    app.toggle_link_preview();
    app.poll_link_preview(false, Duration::ZERO);
    let requested = |app: &App| {
        app.link_preview
            .as_ref()
            .unwrap()
            .selected
            .as_ref()
            .map(|target| target.key.0.clone())
    };
    assert_eq!(requested(&app).as_deref(), Some(path));
    // The companion's pane narrows the host; lay it out again.
    app.reflow(100, 30);
    let alias = std::path::Path::new("/notes/alias/preview.org");
    app.visit_as(alias);
    app.poll_link_preview(false, Duration::ZERO);
    assert_eq!(requested(&app).as_deref(), Some(alias));
    app.visit_as(path);
    app.poll_link_preview(false, Duration::ZERO);
    assert_eq!(requested(&app).as_deref(), Some(path));
}

fn groups_row(app: &App) -> usize {
    app.view
        .plain_rows()
        .position(|row| row.starts_with("Groups:"))
        .unwrap()
}

/// A card under a fresh temporary `notes/` tree whose `Groups:` row lists
/// `groups`, with each listed card's file present; the root, removed when
/// dropped (a failing test included), and the view.
fn card_on_disk(groups: &str, width: usize) -> (tempfile::TempDir, OutlineDocument, App) {
    let root = tempfile::tempdir().unwrap();
    for id in ["C1", "C2", "C3"] {
        let dir = root.path().join("notes").join(id);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("index.org"),
            format!("#+TITLE: {id}\n* {id} body\n"),
        )
        .unwrap();
    }
    let (document, app) = card_view(&root.path().join("notes/C1/index.org"), groups, width);
    (root, document, app)
}

/// Search for `query`, accept the landing, as `C-s QUERY RET` does.
fn search_and_accept(app: &mut App, query: &str) {
    app.start_search(1);
    app.search_mut().unwrap().query = query.into();
    app.refresh_search();
    crate::tui::tests::support::settle_document_search(app);
    assert!(app.search_input_command(Some(crate::tui::keymap::Command::MenuAccept), None, None));
    crate::tui::tests::support::settle_document_search(app);
    assert!(app.search().is_none());
}

/// `core/org-enter` in `nav`, followed to the document it opens.
fn enter_destination(
    nav: &mut crate::tui::Navigation,
    document: &OutlineDocument,
) -> std::path::PathBuf {
    let screen = crate::tui::ScreenSize {
        width: 100,
        height: 30,
    };
    let mut messages = crate::tui::MessageLog::default();
    let mut overlay = crate::tui::Overlay::None;
    let job = crate::tui::run_org_enter(nav, document, &mut messages, &mut overlay, screen)
        .expect("a card link starts an open");
    let opened = crate::tui::tests::support::finish_classified_link_job(
        nav,
        &mut messages,
        &mut overlay,
        job,
        screen,
    )
    .unwrap();
    let crate::tui::navigation::Opened::Document(opened) = opened else {
        panic!("document target")
    };
    nav.finish_visit_document(crate::tui::navigation::Return::History, *opened);
    nav.current_path.clone()
}

/// Ported from C901: the card ID is ordinary text, so the search lands
/// point on its byte and Enter opens the link there.
#[test]
fn search_landing_on_the_second_card_id_opens_that_card() {
    for width in [100, 54] {
        let (root, document, mut app) = card_on_disk("C2, C3", width);
        search_and_accept(&mut app, "C3");
        let path = root.path().join("notes/C1/index.org");
        let mut nav = crate::tui::Navigation::new(app, None, false, path);
        assert_eq!(
            enter_destination(&mut nav, &document),
            root.path().join("notes/C3/index.org"),
            "width {width}"
        );
    }
}

fn enter_target(app: &App) -> String {
    crate::tui::buffer::LineLinks::enter_link(app)
        .unwrap()
        .target
}

/// Ported from C901: identical IDs are told apart by their bytes, so the
/// search occurrence point lands on is the link Enter takes.
#[test]
fn repeated_card_ids_are_told_apart_by_occurrence() {
    for width in [100, 54] {
        let (document, mut app) =
            card_view(std::path::Path::new("notes/C1/index.org"), "C2, C2", width);
        let row = groups_row(&app);
        let links: Vec<_> = app.view.links_on(row).iter().map(|hit| hit.start).collect();
        assert_eq!(links.len(), 2, "both IDs are links");
        // The rendered row is the buffer's generated copy of the line.
        let second = Region::new(document.generated().unwrap())
            .groups()
            .unwrap()
            .value
            .0
            + 4;
        app.start_search(1);
        app.search_mut().unwrap().query = "C2".into();
        app.refresh_search();
        crate::tui::tests::support::settle_document_search(&mut app);
        assert_eq!(app.cursor, row, "the search lands on the card row");
        assert_eq!(app.point_link_span().unwrap().start, links[0]);
        app.move_search_match(1, false);
        assert_eq!(app.point_link_span().unwrap().start, links[1]);
        assert!(app.search_input_command(
            Some(crate::tui::keymap::Command::MenuAccept),
            None,
            None
        ));
        crate::tui::tests::support::settle_document_search(&mut app);
        // The landing is an ordinary point on the second ID's bytes.
        let point = app.source_point().cloned().expect("point on the card row");
        assert!(
            (second..=second + 2).contains(&point.byte()),
            "width {width}: {}",
            point.byte()
        );
        assert_eq!(app.cursor, row);
        assert_eq!(
            app.point_link_span().unwrap().start,
            links[1],
            "width {width}"
        );
        assert_eq!(enter_target(&app), "file:../C2/index.org");
        assert_eq!(
            crate::tui::buffer::LineLinks::enter_link(&app)
                .unwrap()
                .prepared_offset,
            Some(second)
        );
        // The lookup at point allocates nothing.
        let (_, lookups) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                std::hint::black_box(app.point_link_span());
            }
        });
        assert_eq!(lookups, 0);
    }
}

#[test]
fn search_landing_on_a_source_row_keeps_the_source_point_path() {
    let mut app = card_with_groups();
    search_and_accept(&mut app, "x");
    assert!(app.source_point().is_some());
    assert_eq!(enter_target(&app), "file:x.org");
}

/// Ported from C901: Enter and the passive preview follow the card ID at
/// point, and point keeps that ID through motion, reflow and staging.
#[test]
fn card_id_at_point_drives_enter_and_preview() {
    let accepted = || {
        let mut app = card_with_groups();
        search_and_accept(&mut app, "C3");
        assert_eq!(enter_target(&app), "file:../C3/index.org");
        let fact = app.preview_link(false).unwrap();
        assert_eq!(
            (fact.target, fact.card),
            ("C3", true),
            "passive preview follows the same link"
        );
        app
    };
    let kept = |app: &App, case: &str| {
        assert_eq!(app.cursor, groups_row(app), "{case}");
        assert_eq!(enter_target(app), "file:../C3/index.org", "{case}");
        assert_eq!(app.preview_link(false).unwrap().target, "C3", "{case}");
    };
    // A query edit moves the live landing with it.
    let mut app = accepted();
    app.start_search(1);
    for (query, target) in [
        ("C3", "file:../C3/index.org"),
        ("C2", "file:../C2/index.org"),
    ] {
        app.search_mut().unwrap().query = query.into();
        app.refresh_search();
        crate::tui::tests::support::settle_document_search(&mut app);
        assert_eq!(enter_target(&app), target);
    }
    // Cancelling a later search returns point to the accepted ID.
    let mut app = accepted();
    app.start_search(1);
    app.search_mut().unwrap().query = "C2".into();
    app.refresh_search();
    crate::tui::tests::support::settle_document_search(&mut app);
    app.cancel_search();
    crate::tui::tests::support::settle_document_search(&mut app);
    kept(&app, "cancel");
    // Moving off the row and back lands point on the card row's own bytes,
    // where Enter takes the link at point.
    let mut app = accepted();
    app.apply_move(crate::tui::motion::Move::Lines(1));
    app.apply_move(crate::tui::motion::Move::Lines(-1));
    assert_eq!(app.cursor, groups_row(&app));
    let groups = Region::new(app.buffer.prepared_document().generated().unwrap())
        .groups()
        .unwrap()
        .key
        .0;
    assert_eq!(app.source_point().unwrap().byte(), groups);
    // A narrower layout keeps point by its position.
    let mut app = accepted();
    app.reflow(54, 30);
    kept(&app, "reflow");
}

/// A forward search leaves point after the match, on the glyph before it:
/// Enter then takes that link, not the first on the row, on any row.
#[test]
fn search_to_the_second_link_on_a_source_row_enters_it() {
    let source = "* Links\nsee [[file:a.org][alpha]] and [[file:b.org][beta]]\n";
    let path = std::path::Path::new("links.org");
    let document = OutlineDocument::from_source(crate::mode::mode_for(path), source, path);
    let mut app = App::from_test_document(&document, path, 100, 30);
    search_and_accept(&mut app, "beta");
    assert_eq!(enter_target(&app), "file:b.org");
    search_and_accept(&mut app, "alpha");
    assert_eq!(enter_target(&app), "file:a.org");
}

/// Two links that touch share a display boundary: point after `x` stands on
/// `x`'s last glyph, so Enter takes `x` whatever order the links are drawn
/// in, and point on `y`'s first glyph takes `y`.
#[test]
fn touching_links_resolve_by_the_glyph_point_stands_on() {
    let source = "* Links\n[[file:a.org][x]][[file:b.org][y]]\n";
    let path = std::path::Path::new("links.org");
    let document = OutlineDocument::from_source(crate::mode::mode_for(path), source, path);
    let mut app = App::from_test_document(&document, path, 100, 30);
    search_and_accept(&mut app, "x");
    assert_eq!(app.source_point().unwrap().affinity(), Affinity::After);
    assert_eq!(enter_target(&app), "file:a.org");
    // The glyph at the shared boundary, with before affinity, is `y`'s.
    let y = document.find("y]]").unwrap();
    app.point = document.position(y, Affinity::Before);
    assert_eq!(enter_target(&app), "file:b.org");
    search_and_accept(&mut app, "y");
    assert_eq!(enter_target(&app), "file:b.org");
}

#[test]
fn parked_document_waits_for_a_pending_link_preview() {
    use crate::tui::{frame_state, keymap::Command, navigation::Buffer};
    use std::sync::atomic::Ordering;

    let fixture = frame_state::Fixture::new("parked-link-wait");
    std::fs::write(fixture.path("a.org"), "* Origin\n[[file:b.org][target]]\n").unwrap();
    let mut runtime = frame_state::session(&fixture, 200);
    runtime.run_window_command(Command::SplitWindowRight);
    let selected = runtime.frame.selection.selected();
    let other = runtime.frame.selection.windows().next(selected).unwrap();
    let reference = super::super::window::WindowRef {
        frame: runtime.navigation.selected_window_ref().frame,
        window: other,
    };
    let buffer = runtime.navigation.parked_view_mut(reference).unwrap();
    let Buffer::Document(document) = buffer else {
        panic!("parked document")
    };
    let app = &mut document.app;
    app.set_point_row(app.link_hits()[0].row);
    app.toggle_link_preview();
    let gate = app
        .link_preview
        .as_mut()
        .unwrap()
        .preview
        .gate_requests_for_test();
    app.poll_link_preview(false, Duration::ZERO);
    // The companion normally uses async readiness. Exercise its supported
    // synchronous policy while a gated request is pending.
    app.link_preview
        .as_mut()
        .unwrap()
        .preview
        .set_readiness(PreviewReadiness::Synchronous);
    assert!(app.link_preview_waiting(), "the gated preview is pending");
    assert!(!app.waiting_for_code_highlighting());
    assert!(
        buffer.waiting_background(),
        "parked buffer must wait for its preview"
    );
    gate.0.store(true, Ordering::Release);
}
