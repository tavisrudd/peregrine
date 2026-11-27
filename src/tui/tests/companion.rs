//! Tree lifecycle, stages, geometry, input and allocation guarantees.

use crate::document::prepared_text::Projection;
use crate::position::Affinity;
use crate::tui::keymap::Command as ViewCommand;
use crate::tui::motion::PointMotion;
use crate::tui::outline_tree::TreeSearchOwner;
use crate::tui::{App, Canvas, SearchMode};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use std::path::Path;

#[test]
fn painted_tree_link_hover_and_follow_share_the_witness_without_allocating_on_repeat() {
    use crate::tui::buffer::{LineLinks, LinkHover, PresentedLinks};
    use crate::tui::window::{self, WindowPaint};
    let mut stale_wheels = Vec::new();
    for width in [54, 100] {
        for (name, source) in [
            ("tree.org", "* Prefix [[file:target.org][Link]]\n"),
            ("tree.md", "# Prefix [Link](target.org)\n"),
        ] {
            let marker = if name.ends_with(".org") { "*" } else { "#" };
            let heading = format!("{marker} Plain\n");
            let source = format!("{source}{}", heading.repeat(80));
            let mut app = App::new(&source, Path::new(name), width, 30);
            app.enter_tree();
            let mut canvas = Canvas::new(width, 30);
            app.draw(&mut canvas).unwrap();
            app.commit_tree_paint(true);
            let layout = app.frame_layout();
            let target = window::MouseTarget::Companion(layout.window);
            let body = layout.body_input(target).unwrap();
            let tree = app.tree_cache.as_ref().unwrap();
            let (row, link) = &tree.links[0];
            let mouse = MouseEvent {
                kind: MouseEventKind::Moved,
                column: (body.origin.0 + link.start) as u16,
                row: (body.origin.1 + row - tree.top) as u16,
                modifiers: KeyModifiers::NONE,
            };
            assert!(app.hover_link(mouse, layout, target));
            assert!(
                app.hovered_preview_link()
                    .unwrap()
                    .target
                    .ends_with("target.org")
            );
            assert!(
                app.presented_link(mouse, layout, target)
                    .unwrap()
                    .target
                    .ends_with("target.org")
            );
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                for _ in 0..100 {
                    assert!(!app.hover_link(mouse, layout, target));
                    assert!(!app.revalidate_link_hover(Some(true)));
                }
            });
            assert_eq!(allocations, 0);
            let adjacent = MouseEvent {
                column: mouse.column - 1,
                ..mouse
            };
            assert!(app.presented_link(adjacent, layout, target).is_none());
            assert!(app.hover_link(adjacent, layout, target));
            assert!(app.hovered_preview_link().is_none());
            assert!(app.hover_link(mouse, layout, target));
            app.commit_tree_paint(false);
            assert!(app.presented_link(mouse, layout, target).is_none());
            assert!(app.hover_link(mouse, layout, target));
            assert!(app.hovered_preview_link().is_none());
            app.draw(&mut canvas).unwrap();
            app.commit_tree_paint(true);
            assert!(app.hover_link(mouse, layout, target));
            let top = app.tree_cache.as_ref().unwrap().top;
            super::super::wheel_pane(&mut app, Some(true), 1);
            assert!(app.tree_cache.as_ref().unwrap().top > top);
            if app.hovered_preview_link().is_some() || app.echo_message.is_some() {
                stale_wheels.push((width, name));
            }
            app.tree_cache.as_mut().unwrap().top = top;
            app.start_tree_search(false);
            app.draw(&mut canvas).unwrap();
            app.commit_tree_paint(true);
            let layout = app.frame_layout();
            let body = layout.body_input(target).unwrap();
            let tree = app.tree_cache.as_ref().unwrap();
            let (row, link) = &tree.links[0];
            let mouse = MouseEvent {
                kind: MouseEventKind::Moved,
                column: (body.origin.0 + link.start) as u16,
                row: (body.origin.1 + row - tree.top) as u16,
                modifiers: KeyModifiers::NONE,
            };
            assert!(app.hover_link(mouse, layout, target));
            app.tree_mouse_in(
                MouseEvent {
                    kind: MouseEventKind::ScrollDown,
                    ..mouse
                },
                Some(body),
            );
            window::synchronize_companion(&mut app);
            if app.hovered_preview_link().is_some() || app.echo_message.is_some() {
                stale_wheels.push((width, name));
            }
        }
    }
    assert!(
        stale_wheels.is_empty(),
        "wheel retained tree hover: {stale_wheels:?}"
    );
}

#[test]
fn a_cut_tree_link_ends_in_an_ellipsis_that_is_not_its_target() {
    use crate::tui::buffer::PresentedLinks;
    use crate::tui::window::{self, WindowPaint};
    let long = "a link label far too long to fit any tree pane at all";
    for width in [54, 100] {
        for (name, source) in [
            ("cut.org", format!("* Prefix [[file:target.org][{long}]]\n")),
            ("cut.md", format!("# Prefix [{long}](target.org)\n")),
        ] {
            let mut app = App::new(&source, Path::new(name), width, 30);
            app.enter_tree();
            let mut canvas = Canvas::new(width, 30);
            app.draw(&mut canvas).unwrap();
            app.commit_tree_paint(true);
            let layout = app.frame_layout();
            let target = window::MouseTarget::Companion(layout.window);
            let body = layout.body_input(target).unwrap();
            let tree = app.tree_cache.as_ref().unwrap();
            let (row, _) = tree.links[0];
            let y = body.origin.1 + row - tree.top;
            let text = pere_text::strip_ansi(&canvas.row_text(y));
            let ellipsis = text
                .chars()
                .position(|c| c == '…')
                .unwrap_or_else(|| panic!("{name} at {width}: {text:?}"));
            assert!(text.contains("Prefix a link"), "{text:?}");
            let at = |column: usize| MouseEvent {
                kind: MouseEventKind::Moved,
                column: column as u16,
                row: y as u16,
                modifiers: KeyModifiers::NONE,
            };
            assert!(
                app.presented_link(at(ellipsis - 1), layout, target)
                    .is_some_and(|link| link.target.ends_with("target.org"))
            );
            assert!(
                app.presented_link(at(ellipsis), layout, target).is_none(),
                "{name} at {width}: the `…` targets the hidden rest of the link"
            );
        }
    }
}

#[test]
fn accepted_companion_selection_is_visible_after_layout_restores_preview() {
    use crate::tui::window::{self, LinkPreviewSpace};
    for width in [54, 100] {
        for (path, heading) in [("selection.org", "*"), ("selection.md", "#")] {
            let source = format!(
                "{heading} Origin\n{}{heading} Target\nbody\n",
                "body\n\n".repeat(80)
            );
            let mut app = App::new(&source, Path::new(path), width, 30);
            app.link_preview_space = LinkPreviewSpace::RightOrAbove;
            app.enter_tree();
            app.tree_cache.as_mut().unwrap().cursor = 1;
            window::synchronize_companion(&mut app);
            assert_eq!(app.heading_at_cursor().unwrap().title, "Target");
            assert!(window::companion_command(&mut app, ViewCommand::AcceptTree));
            assert!(!app.tree_only());
            assert!(
                app.window_rows().shows_point(),
                "accepted point is offscreen: {path} at {width}"
            );
            assert_eq!(app.heading_at_cursor().unwrap().title, "Target");
        }
    }
}

#[test]
fn companion_fold_commands_project_contents_visibility_and_keep_focus() {
    use crate::tui::{ScreenSize, navigation::Navigation, run_visibility_command, window};
    for width in [100, 54] {
        for (name, raw) in [
            (
                "fold.org",
                "* Root\nbody\n** Child\nbody\n*** Leaf\nbody\n** Sibling\nbody\n* Other\nbody\n",
            ),
            (
                "fold.md",
                "# Root\nbody\n## Child\nbody\n### Leaf\nbody\n## Sibling\nbody\n# Other\nbody\n",
            ),
        ] {
            let path = Path::new(name);
            let document = crate::document::OutlineDocument::from_source(
                crate::mode::mode_for(path),
                raw,
                path,
            );
            let app = App::from_document(&document, path, width, 30);
            let mut nav = Navigation::new(app, None, false, path.to_owned());
            nav.app.enter_tree();
            let screen = ScreenSize { width, height: 30 };
            for (command, count) in [
                (ViewCommand::FoldChildren, 4),
                (ViewCommand::UnfoldChildren, 5),
                (ViewCommand::FoldLevel(1), 2),
                (ViewCommand::FoldMoreLevels, 4),
                (ViewCommand::FoldFewerLevels, 2),
                (ViewCommand::FoldLevel(0), 5),
            ] {
                assert!(
                    run_visibility_command(&mut nav, &document, None, command, screen, None)
                        .is_none()
                );
                assert!(nav.app.tree_only());
                assert_eq!(nav.app.tree_cache.as_ref().unwrap().range_end, count);
                assert_eq!(nav.app.view.headings.len(), count);
                let mut canvas = crate::tui::Canvas::new(width, 30);
                nav.app.draw(&mut canvas).unwrap();
                let (_, allocations) = crate::alloc_count::count_allocations(|| {
                    for _ in 0..5 {
                        nav.app.draw(&mut canvas).unwrap();
                    }
                });
                assert_eq!(allocations, 0);
            }
            nav.app.tree_cache.as_mut().unwrap().cursor = 2;
            window::synchronize_companion(&mut nav.app);
            assert_eq!(nav.app.heading_at_cursor().unwrap().title, "Leaf");
            run_visibility_command(
                &mut nav,
                &document,
                None,
                ViewCommand::FoldLevel(1),
                screen,
                None,
            );
            window::synchronize_companion(&mut nav.app);
            assert_eq!(nav.app.tree_cache.as_ref().unwrap().cursor, 0);
            assert_eq!(nav.app.tree_cache.as_ref().unwrap().range_end, 2);
            assert_eq!(nav.app.heading_at_cursor().unwrap().title, "Root");
            nav.app.set_tree_search(Some(crate::tui::TreeSearch {
                query: "Leaf".to_owned(),
                input_cursor: 4,
                matches: Vec::new(),
                selected: 0,
                origin_cursor: 0,
                origin_top: 0,
                direction: 1,
            }));
            nav.app.refresh_tree_search();
            nav.app.wait_tree_labels();
            assert!(nav.app.tree_search().unwrap().matches.is_empty());
        }
    }
}

#[test]
fn staged_companion_folds_adopt_the_new_projection() {
    use crate::tui::{ScreenSize, navigation::Navigation, run_visibility_command, window};
    let raw = format!(
        "* Root\n{}** Child\nbody\n*** Leaf\nbody\n* Other\nbody\n",
        "long body text\n".repeat(6000)
    );
    let path = Path::new("large-fold.org");
    let document =
        crate::document::OutlineDocument::from_source(&crate::document::mode::ORG_MODE, &raw, path);
    for width in [100, 54] {
        let app = App::from_document(&document, path, width, 30);
        let mut nav = Navigation::new(app, None, false, path.to_owned());
        nav.app.enter_tree();
        let screen = ScreenSize { width, height: 30 };
        for (command, count) in [
            (ViewCommand::FoldChildren, 3),
            (ViewCommand::UnfoldChildren, 4),
            (ViewCommand::FoldLevel(1), 2),
            (ViewCommand::FoldLevel(0), 4),
        ] {
            run_visibility_command(&mut nav, &document, None, command, screen, None);
            if let Some(stage) = nav.stage_rx.take() {
                nav.app.adopt_stage(stage.recv().unwrap());
            }
            window::synchronize_companion(&mut nav.app);
            assert!(nav.app.tree_only());
            assert_eq!(nav.app.tree_cache.as_ref().unwrap().range_end, count);
            assert_eq!(nav.app.view.headings.len(), count);
        }
    }
}

#[test]
fn companion_fold_projection_waits_until_contents_preview_ends() {
    use crate::tui::buffer::{PickerPanel, PickerRows};
    let mut app = App::new(
        "* Root\nbody\n** Child\nbody\n* Other\nbody\n",
        Path::new("preview-fold.org"),
        100,
        30,
    );
    app.enter_tree();
    app.set_picker(Some(PickerRows {
        contents_only: true,
        rows: 10,
        current_line: false,
    }));
    let before = app.tree_cache.as_ref().unwrap().lines.builds;
    app.folded.insert(app.outline[0].offset);
    app.reflow(100, 30);
    assert_eq!(app.tree_cache.as_ref().unwrap().range_end, 3);
    assert_eq!(app.tree_cache.as_ref().unwrap().lines.builds, before);
    app.set_picker(None);
    assert_eq!(app.tree_cache.as_ref().unwrap().range_end, 2);
    assert_eq!(app.tree_cache.as_ref().unwrap().lines.builds, 0);
}

#[test]
fn companion_rows_survive_contents_folds_reflow_and_hidden_bury() {
    use crate::tui::navigation::{Buffer, BufferList, DocumentBuffer};
    for width in [100, 54] {
        let source = (0..120)
            .map(|i| format!("* Heading {i}\nbody\n** Child {i}\nchild body\n"))
            .collect::<String>();
        let path = std::path::PathBuf::from(format!("companion-{width}.org"));
        let mut app = App::new(&source, &path, width, 30);
        app.enter_tree();
        let mut canvas = crate::tui::Canvas::new(width, 30);
        app.draw(&mut canvas).unwrap();
        let tree = app.tree_cache.as_ref().unwrap();
        assert_eq!(
            tree.lines.builds,
            crate::tui::window::CompanionView::companion_height(&app)
        );
        assert!(
            tree.lines[100].is_empty(),
            "offscreen rows are not rendered"
        );
        app.cancel_tree();
        app.folded.insert(app.outline[0].offset);
        app.reflow(width, 30);
        app.reflow(width.saturating_sub(5), 30);
        assert_eq!(app.tree_cache.as_ref().unwrap().lines.builds, 0);
        assert_eq!(app.tree_cache.as_ref().unwrap().levels.len(), 239);
        let tree = app.tree_cache.as_mut().unwrap();
        tree.cursor = 82;
        tree.top = 75;
        tree.range_start = 80;
        tree.range_end = 90;
        let mut buffers = BufferList::default();
        let key = (path, None);
        buffers.bury(
            key.clone(),
            Buffer::Document(Box::new(DocumentBuffer {
                app,
                source: None,
                stage_rx: None,
                partial_zoom: false,
                fold_return: None,
                theme_stage_generation: None,
            })),
        );
        let Buffer::Document(buffer) = buffers.take(&key).unwrap().split().1 else {
            panic!("document buffer");
        };
        let app = buffer.app;
        assert!(!app.tree_only());
        let tree = app.tree_cache.as_ref().unwrap();
        assert_eq!(
            (tree.cursor, tree.top, tree.range_start, tree.range_end),
            (82, 75, 80, 90)
        );
        assert!(app.folded.contains(&app.outline[0].offset));
        assert_eq!(tree.lines.builds, 0);
    }
}

#[test]
fn a_background_reflow_keeps_the_companion_shown_or_hidden() {
    let source = "* Root\nbody\n** Child\nbody\n* Other\nbody\n";
    for shown in [true, false] {
        let mut app = App::new(source, Path::new("stage.org"), 100, 30);
        app.enter_tree();
        app.tree_cache.as_mut().unwrap().cursor = 2;
        app.tree_cache.as_mut().unwrap().top = 1;
        if !shown {
            app.cancel_tree();
        }
        let builds = app.tree_cache.as_ref().unwrap().lines.builds;
        let mut next = App::from_document_with_runtime(
            app.buffer.prepared_document(),
            Path::new("stage.org"),
            100,
            30,
            app.buffer.runtime().clone(),
        );
        next.folded.insert(0);
        next.reflow(100, 30);
        app.adopt_stage(next);
        assert_eq!(app.tree_only(), shown);
        let tree = app.tree_cache.as_ref().unwrap();
        assert_eq!((tree.cursor, tree.top), (2, 1));
        assert_eq!(tree.lines.builds, builds);
    }
}

#[test]
fn companion_commands_preview_without_marks_and_restore_origin() {
    use crate::tui::window::{self, CompanionView};
    for width in [100, 54] {
        let text = (0..80)
            .map(|i| format!("* Heading {i}\nbody {i}\n"))
            .collect::<String>();
        let mut app = App::new(&text, Path::new("pair.org"), width, 30);
        app.move_point(3);
        let origin = app.current_mark().unwrap();
        assert!(app.frame_layout().companion.is_none());
        app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
        if !app.tree_only() {
            app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
        }
        assert!(app.tree_only());
        assert_eq!(app.frame_layout().companion.is_some(), width == 100);
        app.tree_cache.as_mut().unwrap().cursor = 60;
        window::synchronize_companion(&mut app);
        assert_eq!(
            app.heading_at_cursor().unwrap().offset,
            app.outline[60].offset
        );
        assert!(app.top > 0);
        assert!(
            app.buffer.marks().is_empty(),
            "preview movement does not push marks"
        );
        app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert_eq!(app.current_mark(), Some(origin.clone()));
        assert!(!app.tree_only());
        assert!(app.companion().unwrap().shown);
        window::focus_companion(&mut app, true, false);
        app.tree_cache.as_mut().unwrap().cursor = 50;
        window::synchronize_companion(&mut app);
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(*app.buffer.marks(), vec![origin]);
        assert!(!app.tree_only());
        assert_eq!(app.frame_layout().companion.is_some(), width == 100);
        app.move_point(-4);
        window::synchronize_companion(&mut app);
        assert_eq!(
            app.companion().unwrap().cursor,
            app.contents_entry().unwrap()
        );
    }
}

#[test]
fn companion_focus_keys_open_accept_and_hide_without_killing_contents() {
    use crate::tui::window::{self, CompanionView};
    for (width, height, immediate_focus) in [(100, 30, false), (54, 30, true)] {
        for (path, text) in [
            ("toggle.org", "* First\nbody\n* Second\nbody\n"),
            ("toggle.md", "# First\nbody\n# Second\nbody\n"),
        ] {
            let mut app = App::new(text, Path::new(path), width, height);
            let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
            let before = app.current_mark();
            app.key(key(KeyCode::Char('t')));
            assert_eq!(app.tree_only(), immediate_focus);
            assert!(app.companion().unwrap().shown);
            assert_eq!(app.current_mark(), before);
            for exit in [
                KeyCode::Char('t'),
                KeyCode::Enter,
                KeyCode::Char('q'),
                KeyCode::Char('-'),
            ] {
                if !app.companion().unwrap().shown {
                    app.key(key(KeyCode::Char('t')));
                    assert_eq!(app.tree_only(), immediate_focus);
                }
                if !app.tree_only() {
                    app.key(key(KeyCode::Char('t')));
                }
                assert!(app.tree_only());
                assert!(!app.key(key(exit)), "tree exit must not kill contents");
                assert!(!app.tree_only());
                assert_eq!(
                    app.companion().unwrap().shown,
                    !matches!(exit, KeyCode::Char('q' | '-'))
                );
                assert_eq!(app.current_mark(), before);
            }
            app.key(key(KeyCode::Char('t')));
            if !app.tree_only() {
                app.key(key(KeyCode::Char('t')));
            }
            app.key(key(KeyCode::Down));
            window::synchronize_companion(&mut app);
            let selected = app.current_mark();
            assert_ne!(selected, before);
            app.key(key(KeyCode::Char('t')));
            assert!(!app.tree_only());
            assert!(app.companion().unwrap().shown);
            assert_eq!(app.current_mark(), selected);
        }
    }
}

#[test]
fn hide_tree_from_contents_preserves_position_and_does_not_summon() {
    use crate::tui::window::{self, CompanionView};

    for (path, prefix) in [
        ("hide-from-contents.org", "*"),
        ("hide-from-contents.md", "#"),
    ] {
        let text = (0..80)
            .map(|index| format!("{prefix} Heading {index}\nbody\n"))
            .collect::<String>();
        let mut app = App::new(&text, Path::new(path), 100, 30);
        window::focus_companion(&mut app, true, false);
        window::focus_companion(&mut app, false, false);
        assert!(app.companion().unwrap().shown);
        assert!(!app.tree_focused());

        app.move_point(100);
        assert!(app.top > 0);
        let point = app.current_mark();
        let rows = (app.cursor, app.top);
        app.tree_cache.as_mut().unwrap().cursor = 1;

        assert!(window::companion_command(&mut app, ViewCommand::HideTree));
        assert!(!app.companion().unwrap().shown);
        assert!(!app.tree_focused());
        assert_eq!(app.current_mark(), point);
        assert_eq!((app.cursor, app.top), rows);
        assert!(!window::companion_command(&mut app, ViewCommand::HideTree));
        assert!(!app.companion().unwrap().shown);
    }

    let mut app = App::new("* First\n", Path::new("hidden.org"), 100, 30);
    assert!(app.companion().is_none());
    assert!(!window::companion_command(&mut app, ViewCommand::HideTree));
    assert!(app.companion().is_none());
}

#[test]
fn summoned_companion_focus_uses_available_body_rows() {
    use crate::tui::window::CompanionView;
    for (height, focused) in [(10, true), (11, false)] {
        let mut app = App::new("* First\nbody\n", Path::new("short.org"), 100, height);
        let before = app.current_mark();
        app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
        assert!(app.companion().unwrap().shown);
        assert_eq!(app.tree_focused(), focused);
        assert_eq!(app.current_mark(), before);
        if focused {
            app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
            assert!(!app.tree_focused());
            assert_eq!(app.current_mark(), before);
        }
    }
}

#[test]
fn inactive_companion_mouse_bindings_preserve_contents_focus() {
    use crate::tui::{
        ViewCommand,
        window::{self, CompanionView},
    };
    for (path, raw) in [
        (
            "inactive.org",
            "preamble\n\n* First 漢字\nbody\n* Last\nbody\n",
        ),
        (
            "inactive.md",
            "preamble\n\n# First 漢字\nbody\n# Last\nbody\n",
        ),
    ] {
        let mut app = App::new(raw, Path::new(path), 100, 30);
        app.enter_tree();
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let mut canvas = crate::tui::Canvas::new(100, 30);
        app.draw(&mut canvas).unwrap();
        let end = app.companion_label_end(1).unwrap();
        for column in [0, end - 1, end] {
            let click = MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: column as u16,
                row: 2,
                modifiers: KeyModifiers::NONE,
            };
            let binding = window::inactive_companion_mouse(&app, click).unwrap();
            assert_eq!(binding.command, ViewCommand::AcceptTree);
            window::run_companion_mouse(&mut app, binding);
            assert!(!app.tree_only());
            assert_eq!(app.heading_at_cursor().unwrap().title, "First 漢字");
            assert_eq!(app.companion().unwrap().cursor, 1);
        }
        let origin = app.current_mark();
        let top = app.top;
        let selected = app.companion().unwrap().cursor;
        let click = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: (app.companion_label_end(2).unwrap() + 1) as u16,
            row: 3,
            modifiers: KeyModifiers::NONE,
        };
        let binding = window::inactive_companion_mouse(&app, click).unwrap();
        assert_eq!(binding.command, ViewCommand::ToggleTree);
        window::run_companion_mouse(&mut app, binding);
        assert!(app.tree_only());
        assert_eq!(app.current_mark(), origin);
        assert_eq!(app.top, top);
        assert_eq!(app.companion().unwrap().cursor, selected);
        assert!(window::inactive_companion_mouse(&app, click).is_none());
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let front = MouseEvent {
            row: 1,
            column: 0,
            ..click
        };
        let binding = window::inactive_companion_mouse(&app, front).unwrap();
        window::run_companion_mouse(&mut app, binding);
        assert!(!app.tree_only());
        assert_eq!(app.cursor, 0);
    }
}

#[test]
fn companion_ctrl_click_requires_a_presented_node_label() {
    use crate::tui::window::{self, CompanionView, MouseTarget};
    let mut app = App::new(
        "* First\nbody\n* Second\nbody\n* Third\nbody\n",
        Path::new("ctrl-tree-hit.org"),
        100,
        24,
    );
    app.enter_tree();
    app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    app.companion_mut().unwrap().top = 1;
    let layout = app.frame_layout();
    let target = MouseTarget::Companion(layout.window);
    let body = layout.body_input(target).unwrap();
    let click = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: app.companion_label_end(1).unwrap() as u16,
        row: body.origin.1 as u16,
        modifiers: KeyModifiers::CONTROL,
    };
    let binding = window::companion_node_click(&app, click, Some(body)).unwrap();
    assert_eq!(binding.command, ViewCommand::SelectAndHideTree);
    for invalid in [
        MouseEvent {
            column: (app.companion_label_end(1).unwrap() + 1) as u16,
            ..click
        },
        MouseEvent {
            row: (body.origin.1 + body.visible.height) as u16,
            ..click
        },
    ] {
        assert!(window::companion_node_click(&app, invalid, Some(body)).is_none());
    }
    assert!(window::companion_node_click(&app, click, None).is_none());
}

#[test]
fn companion_ctrl_click_accepts_clicked_node_and_hides_from_both_focus_states() {
    use crate::tui::{
        Canvas,
        window::{self, CompanionView, MouseTarget},
    };
    for focused in [false, true] {
        let mut app = App::new(
            "* Origin\nbody\n* Target\nbody\n* Other\nbody\n",
            Path::new("ctrl-tree-accept.org"),
            100,
            24,
        );
        app.set_point_row(1);
        app.enter_tree();
        let origin = app.current_mark().unwrap();
        if !focused {
            app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        }
        app.companion_mut().unwrap().cursor = 0;
        app.companion_mut().unwrap().top = 1;
        let layout = app.frame_layout();
        let target = MouseTarget::Companion(layout.window);
        let body = layout.body_input(target).unwrap();
        let mut canvas = Canvas::new(100, 24);
        app.draw_in(&mut canvas, layout).unwrap();
        let click = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: app.companion_label_end(1).unwrap() as u16,
            row: body.origin.1 as u16,
            modifiers: KeyModifiers::CONTROL,
        };
        let binding = window::companion_node_click(&app, click, Some(body)).unwrap();
        window::run_companion_mouse(&mut app, binding);
        assert!(!app.companion().unwrap().shown);
        assert!(!app.tree_only());
        assert_eq!(app.heading_at_cursor().unwrap().title, "Target");
        assert!(
            app.buffer
                .marks()
                .iter()
                .any(|mark| mark.same_location(&origin))
        );
    }
}

#[test]
fn inactive_companion_visit_waits_for_a_fold_without_taking_focus() {
    use crate::tui::{navigation::Navigation, window};
    let path = Path::new("inactive-fold.org");
    let mut app = App::new(
        "* Root\nbody\n** Child\nchild body\n* Last\nlast body\n",
        path,
        100,
        30,
    );
    let held_tree = app.build_tree();
    app.folded.insert(app.outline[0].offset);
    app.reflow(100, 30);
    app.tree_cache = Some(held_tree);
    app.enter_tree();
    app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    let mut canvas = crate::tui::Canvas::new(100, 30);
    app.draw(&mut canvas).unwrap();
    let origin = app.current_mark().unwrap();
    let mut nav = Navigation::new(app, None, false, path.to_owned());
    let binding = window::inactive_companion_mouse(
        &nav.app,
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 0,
            row: 2,
            modifiers: KeyModifiers::NONE,
        },
    )
    .unwrap();
    window::run_companion_mouse(&mut nav.app, binding);
    assert!(!nav.app.tree_only());
    assert!(nav.app.tree_cache.as_ref().unwrap().state.accepting);
    let change = nav.app.stage_start.take().unwrap();
    crate::tui::preparation::stage_planned_view_change(&mut nav, change);
    let next = nav.stage_rx.take().unwrap().recv().unwrap();
    nav.app.adopt_stage(next);
    window::synchronize_companion(&mut nav.app);
    assert!(!nav.app.tree_only());
    assert!(!nav.app.tree_cache.as_ref().unwrap().state.accepting);
    assert_eq!(nav.app.heading_at_cursor().unwrap().title, "Child");
    assert_eq!(*nav.app.buffer.marks(), vec![origin]);
}

#[test]
fn companion_ctrl_click_hides_after_a_folded_target_is_prepared() {
    use crate::tui::{
        Canvas,
        navigation::Navigation,
        window::{self, CompanionView},
    };
    let path = Path::new("inactive-fold.org");
    let mut app = App::new(
        "* Root\nbody\n** Child\nchild body\n* Last\nlast body\n",
        path,
        100,
        30,
    );
    let held_tree = app.build_tree();
    app.folded.insert(app.outline[0].offset);
    app.reflow(100, 30);
    app.tree_cache = Some(held_tree);
    app.enter_tree();
    app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    let mut canvas = Canvas::new(100, 30);
    app.draw(&mut canvas).unwrap();
    let origin = app.current_mark().unwrap();
    let layout = app.frame_layout();
    let target = crate::tui::window::MouseTarget::Companion(layout.window);
    let body = layout.body_input(target).unwrap();
    let click = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: app.companion_label_end(1).unwrap() as u16,
        row: (body.origin.1 + 1) as u16,
        modifiers: KeyModifiers::CONTROL,
    };
    let binding = window::companion_node_click(&app, click, Some(body)).unwrap();
    let mut nav = Navigation::new(app, None, false, path.to_owned());
    window::run_companion_mouse(&mut nav.app, binding);
    assert!(nav.app.tree_only());
    assert!(nav.app.companion().unwrap().accepting);
    assert!(nav.app.companion().unwrap().hide_after_accept);
    let change = nav.app.stage_start.take().unwrap();
    crate::tui::preparation::stage_planned_view_change(&mut nav, change);
    let next = nav.stage_rx.take().unwrap().recv().unwrap();
    nav.app.adopt_stage(next);
    window::synchronize_companion(&mut nav.app);
    assert!(!nav.app.tree_only());
    assert!(!nav.app.companion().unwrap().shown);
    assert_eq!(nav.app.heading_at_cursor().unwrap().title, "Child");
    assert_eq!(*nav.app.buffer.marks(), vec![origin]);
}

#[test]
fn routed_companion_clicks_select_front_matter_and_ignore_the_header() {
    use crate::tui::window::{self, CompanionView};
    for (path, raw) in [
        (
            "click.org",
            "preamble\nmore preamble\n* First\nbody\n* Second\nbody\n",
        ),
        (
            "click.md",
            "preamble\nmore preamble\n# First\nbody\n# Second\nbody\n",
        ),
    ] {
        for width in [100, 54] {
            let mut app = App::new(raw, Path::new(path), width, 30);
            app.enter_tree();
            app.key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
            let mut frame = crate::tui::Canvas::new(width, 30);
            app.draw(&mut frame).unwrap();
            let layout = app.frame_layout();
            let tree = layout.companion.unwrap_or(layout.rects);
            let at = |row| {
                layout
                    .route_mouse(MouseEvent {
                        kind: MouseEventKind::Down(MouseButton::Left),
                        column: tree.total.x as u16 + 2,
                        row: row as u16,
                        modifiers: KeyModifiers::NONE,
                    })
                    .unwrap()
                    .event
            };
            let header = at(tree.header.y);
            assert!(!app.header_mouse(header).0);
            assert!(!app.tree_mouse(header));
            assert_eq!(app.companion().unwrap().cursor, 1);
            let first = at(tree.body.y);
            assert!(!app.header_mouse(first).0);
            assert!(app.tree_mouse(first));
            window::synchronize_companion(&mut app);
            assert_eq!(app.companion().unwrap().cursor, 0);
            assert_eq!(app.cursor, 0);
            app.companion_mut().unwrap().repeated_click = true;
            assert!(app.tree_mouse(first));
            assert!(!app.tree_only());
            assert_eq!(app.cursor, 0);
        }
    }
}

#[test]
fn front_matter_is_an_outline_entry_without_a_rendered_heading() {
    use crate::tui::window::{self, CompanionView};
    for extension in ["org", "md"] {
        let raw = if extension == "org" {
            "Preamble.\n\n* First\nbody\n* Last\n"
        } else {
            "Preamble.\n\n# First\nbody\n# Last\n"
        };
        let path = std::path::PathBuf::from(format!("front.{extension}"));
        let document =
            crate::document::OutlineDocument::from_source(crate::mode::mode_for(&path), raw, &path);
        for width in [100, 54] {
            let mut app = App::from_document(&document, &path, width, 30);
            assert_eq!(app.outline.len(), 3);
            app.enter_tree();
            let tree = app.tree_cache.as_ref().unwrap();
            assert_eq!(pere_text::strip_ansi(&tree.lines[0]), "Front Matter");
            assert_eq!(tree.offsets.len(), 3);
            assert_eq!(app.contents_entry(), Some(0));
            app.key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
            window::synchronize_companion(&mut app);
            assert_eq!(app.heading_at_cursor().unwrap().title, "First");
            app.key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
            window::synchronize_companion(&mut app);
            assert_eq!(app.cursor, 0);
            app.key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
            for ch in "Front Matter".chars() {
                app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
            }
            assert_eq!(app.tree_cache.as_ref().unwrap().cursor, 0);
            assert_eq!(app.outline.len(), 3);
        }
    }
}

#[test]
fn preamble_searches_share_outline_data_and_preserve_heading_parents() {
    for width in [100, 54] {
        for (path, stars) in [("preamble.org", "*"), ("preamble.md", "#")] {
            let source = format!(
                "Preamble text.\n\n{stars} Root\nroot body\n{stars}{stars} Child\nchild body\n{stars} Last\nlast body\n"
            );
            let mut app = App::new(&source, Path::new(path), width, 30);
            assert!(app.outline[0].preamble);
            assert_eq!(app.outline[0].offset, 0);
            assert_eq!(app.outline[2].parent, Some(1));
            assert_eq!(
                app.search_candidates(SearchMode::Headings, "Matter Front"),
                [0]
            );
            assert_eq!(
                app.search_candidates(SearchMode::Headings, "Root Child"),
                [2]
            );
            app.preview_outline_candidate(3);
            let origin = app.cursor;
            app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::ALT));
            for ch in "Front Matter".chars() {
                app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
            }
            assert_eq!(app.search().unwrap().matches, [0]);
            assert_eq!(app.cursor, 0);
            app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
            assert_eq!(app.cursor, origin);
            app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::ALT));
            for ch in "Front Matter".chars() {
                app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
            }
            app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
            assert_eq!(app.cursor, 0);
            app.preview_outline_candidate(3);
            app.enter_tree();
            for (code, modifiers) in [
                (KeyCode::Char('/'), KeyModifiers::NONE),
                (KeyCode::Char('s'), KeyModifiers::CONTROL),
                (KeyCode::Char('r'), KeyModifiers::CONTROL),
            ] {
                app.key(KeyEvent::new(code, modifiers));
                for ch in "Front Matter".chars() {
                    app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
                }
                app.wait_tree_labels();
                assert_eq!(app.tree_search().unwrap().matches, [0]);
                assert_eq!(app.tree_cache.as_ref().unwrap().cursor, 0);
                app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
                assert_eq!(app.tree_cache.as_ref().unwrap().cursor, 3);
            }
            app.folded.insert(app.outline[1].offset);
            app.refresh_tree_cache();
            assert_eq!(app.tree_cache.as_ref().unwrap().projection.node(2), Some(3));
            app.narrowed_to = Some(app.outline[1].offset);
            assert!(
                app.search_candidates(SearchMode::Headings, "Front Matter")
                    .is_empty()
            );
            assert_eq!(app.search_candidates(SearchMode::Headings, "Child"), [2]);
        }
    }
    let app = App::new("* First\nbody\n", Path::new("no-preamble.org"), 100, 30);
    assert!(!app.outline[0].preamble);
    assert!(
        app.search_candidates(SearchMode::Headings, "Front Matter")
            .is_empty()
    );
}

#[test]
fn warm_preamble_tree_preparation_does_not_allocate() {
    for width in [100, 54] {
        let mut app = App::new(
            "Preamble.\n* First\nbody\n* Last\n",
            Path::new("preamble.org"),
            width,
            30,
        );
        app.enter_tree();
        app.prepare_tree_rows();
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..20 {
                app.prepare_tree_rows();
            }
        });
        assert_eq!(allocations, 0);
    }
}

#[test]
fn contents_before_the_outline_selects_front_matter() {
    use crate::tui::window::{self, CompanionView};
    let mut app = App::new(
        "#+title: Title\n* First\nbody\n* Last\nbody\n",
        Path::new("leading.org"),
        100,
        30,
    );
    app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
    if !app.tree_only() {
        app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
    }
    app.tree_cache.as_mut().unwrap().cursor = 1;
    window::synchronize_companion(&mut app);
    app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    app.point_to_start();
    assert_eq!(app.contents_entry(), Some(0));
    window::synchronize_companion(&mut app);
    let tree = app.companion().unwrap();
    assert_eq!((tree.cursor, tree.top), (0, 0));
}

#[test]
fn named_companion_accept_waits_for_viewport_adoption_and_relands_selection() {
    use crate::tui::{
        ViewCommand,
        navigation::Navigation,
        window::{self, CompanionView},
    };
    for width in [100, 54] {
        for command in [ViewCommand::AcceptTree, ViewCommand::HideTree] {
            let text = format!(
                "* Root\n{}* Child\nchild body\n",
                "long body text\n".repeat(6000)
            );
            let path = Path::new("accept-stage.org");
            let document = crate::document::OutlineDocument::from_source(
                &crate::document::mode::ORG_MODE,
                &text,
                path,
            );
            let mut app = App::from_document(&document, path, width, 30);
            window::focus_companion(&mut app, true, false);
            app.reflow(width, 30);
            let mut nav = Navigation::new(app, None, false, path.to_owned());
            crate::tui::stage_view_change(&mut nav, (false, Default::default(), None));
            assert!(nav.app.viewport_preview.is_some());
            nav.app.tree_cache.as_mut().unwrap().cursor = 1;
            window::synchronize_companion(&mut nav.app);
            assert_eq!(nav.app.companion().unwrap().previewed, Some(1));
            assert_ne!(nav.app.contents_entry(), Some(1));
            crate::tui::run_companion_command(
                &mut nav,
                &document,
                None,
                command,
                crate::tui::ScreenSize { width, height: 30 },
                None,
            )
            .unwrap();
            assert_eq!(nav.stage_wait.map(|d| d.command), Some(command));
            assert_eq!(nav.app.companion().unwrap().previewed, Some(1));
            window::synchronize_companion(&mut nav.app);
            let next = nav.stage_rx.take().unwrap().recv().unwrap();
            nav.app.adopt_stage(next);
            crate::tui::run_waiting_command(
                &mut nav,
                &document,
                None,
                crate::tui::ScreenSize { width, height: 30 },
            );
            assert!(!nav.app.tree_focused());
            assert_eq!(nav.app.contents_entry(), Some(1));
            assert_eq!(
                nav.app.companion().unwrap().shown,
                command == ViewCommand::AcceptTree
            );
        }
    }
}

#[test]
fn contents_hide_waits_for_staged_geometry_before_hiding() {
    use crate::tui::{
        navigation::Navigation,
        window::{self, CompanionView},
    };

    let text = format!(
        "* Root\n{}* Child\nchild body\n",
        "long body text\n".repeat(6000)
    );
    let path = Path::new("contents-hide-stage.org");
    let document = crate::document::OutlineDocument::from_source(
        &crate::document::mode::ORG_MODE,
        &text,
        path,
    );
    let mut app = App::from_document(&document, path, 100, 30);
    window::focus_companion(&mut app, true, false);
    window::focus_companion(&mut app, false, false);
    let point = app.current_mark();
    let rows = (app.cursor, app.top);
    let mut nav = Navigation::new(app, None, false, path.to_owned());
    crate::tui::stage_view_change(&mut nav, (false, Default::default(), None));
    assert!(nav.app.viewport_preview.is_some());

    assert!(
        crate::tui::run_companion_command(
            &mut nav,
            &document,
            None,
            ViewCommand::HideTree,
            crate::tui::ScreenSize {
                width: 100,
                height: 30,
            },
            None
        )
        .unwrap()
    );
    assert_eq!(
        nav.stage_wait.map(|d| d.command),
        Some(ViewCommand::HideTree)
    );
    assert!(nav.app.companion().unwrap().shown);

    window::synchronize_companion(&mut nav.app);
    let next = nav.stage_rx.take().unwrap().recv().unwrap();
    nav.app.adopt_stage(next);
    crate::tui::run_waiting_command(
        &mut nav,
        &document,
        None,
        crate::tui::ScreenSize {
            width: 100,
            height: 30,
        },
    );
    assert!(!nav.app.companion().unwrap().shown);
    assert!(!nav.app.tree_focused());
    assert_eq!(nav.app.current_mark(), point);
    assert_eq!((nav.app.cursor, nav.app.top), rows);
}

#[test]
fn companion_accept_and_cancel_survive_an_unfinished_fold_stage() {
    use crate::tui::{navigation::Navigation, window};
    for code in [
        KeyCode::Esc,
        KeyCode::Enter,
        KeyCode::Char('t'),
        KeyCode::Char('q'),
        KeyCode::Char('-'),
    ] {
        let cancel = code == KeyCode::Esc;
        let path = Path::new("pending-pair.org");
        let mut app = App::new(
            "* Root\nbody\n** Child\nchild body\n* Last\nlast body\n",
            path,
            100,
            30,
        );
        let held_tree = app.build_tree();
        app.folded.insert(app.outline[0].offset);
        app.reflow(100, 30);
        app.tree_cache = Some(held_tree);
        let origin = app.current_mark().unwrap();
        let mut nav = Navigation::new(app, None, false, path.to_owned());
        nav.app
            .key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
        nav.app
            .key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
        nav.app.tree_cache.as_mut().unwrap().cursor = 1;
        window::synchronize_companion(&mut nav.app);
        let change = nav.app.stage_start.take().unwrap();
        crate::tui::preparation::stage_planned_view_change(&mut nav, change);
        nav.app.key(KeyEvent::new(code, KeyModifiers::NONE));
        let next = nav.stage_rx.take().unwrap().recv().unwrap();
        nav.app.adopt_stage(next);
        window::synchronize_companion(&mut nav.app);
        assert!(!nav.app.tree_only());
        assert_eq!(
            nav.app.tree_cache.as_ref().unwrap().state.shown,
            !matches!(code, KeyCode::Char('q' | '-'))
        );
        if cancel {
            assert_eq!(
                nav.app.current_mark().unwrap().source_line,
                origin.source_line
            );
            assert!(nav.app.buffer.marks().is_empty());
        } else {
            assert_eq!(
                nav.app.heading_at_cursor().unwrap().offset,
                nav.app.outline[1].offset
            );
            assert_eq!(*nav.app.buffer.marks(), vec![origin]);
        }
    }
}

#[test]
fn entering_the_tree_pointer_clears_contents_hover_and_requests_a_frame() {
    use crate::tui::window::CompanionView;
    let mut app = App::new(
        "* Root\n[[https://example.com][target]]\n",
        Path::new("pointer.org"),
        100,
        30,
    );
    // The link row, at the top of the file without a header row.
    app.mouse(MouseEvent {
        kind: MouseEventKind::Moved,
        row: app.screen_row(1) as u16,
        column: 3,
        modifiers: KeyModifiers::NONE,
    });
    assert!(app.hovering_link());
    assert!(app.pointer_window(Some(true)));
    assert!(!app.hovering_link());
    assert!(app.echo_message.is_none());
    assert!(!app.pointer_window(None));
    assert!(!app.tree_only());
}

#[test]
fn picker_previews_suspend_existing_companions_without_preparing_rows() {
    use crate::tui::{
        buffer::{self, PickerPanel},
        window::CompanionView,
    };
    for width in [100, 54] {
        let mut app = App::new("* Candidate\nbody\n", Path::new("candidate.org"), width, 30);
        app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
        if !app.tree_only() {
            app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
        }
        let tree = app.tree_cache.as_ref().unwrap();
        let saved = (tree.cursor, tree.top, tree.lines.builds);
        app.set_picker(Some(buffer::PickerRows {
            contents_only: true,
            rows: 10,
            current_line: false,
        }));
        app.reflow(width, 30);
        let mut frame = Canvas::new(width, 30);
        for _ in 0..3 {
            crate::tui::window::synchronize_companion(&mut app);
            app.draw(&mut frame).unwrap();
        }
        assert!(!app.tree_only());
        assert!(app.frame_layout().companion.is_none());
        assert_eq!(app.frame_layout().rects.body.width, width);
        assert_eq!(app.frame_layout().rects.header.height, 0);
        assert!(frame.row_text(0).contains("Candidate"));
        let tree = app.tree_cache.as_ref().unwrap();
        assert_eq!((tree.cursor, tree.top, tree.lines.builds), saved);
        assert!(tree.state.shown);
        app.set_picker(None);
        assert!(app.tree_focused());
        assert_eq!(app.frame_layout().companion.is_some(), width == 100);
    }
}

#[test]
fn companion_resize_stages_width_and_preserves_the_buffer_tree() {
    use crate::tui::{ScreenSize, fit_active_view, window::CompanionView};
    let mut app = App::new(&"* Root\nbody\n".repeat(80), Path::new("pair.org"), 100, 30);
    app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
    if !app.tree_only() {
        app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
    }
    app.tree_cache.as_mut().unwrap().cursor = 79;
    let mut stage = None;
    for (width, retained) in [(100, false), (54, false), (100, true)] {
        assert!(fit_active_view(
            ScreenSize { width, height: 30 },
            &mut app,
            None,
            &mut stage
        ));
        let requested = app.frame_layout().rects.body.width;
        if retained {
            // The buffer retained this width's render: it is adopted at once.
            assert!(stage.is_none());
        } else {
            assert_ne!(
                app.rendered_width, requested,
                "old rows stay intact until the worker lands"
            );
            let next = stage.take().unwrap().recv().unwrap();
            assert!(
                next.tree_cache.is_none(),
                "reflow does not rebuild the buffer companion"
            );
            app.adopt_stage(next);
        }
        assert_eq!(app.rendered_width, requested);
        crate::tui::window::synchronize_companion(&mut app);
        let tree = app.companion().unwrap();
        assert_eq!(tree.cursor, 79);
        assert!((tree.top..tree.top + app.companion_height()).contains(&tree.cursor));
        assert!(tree.shown);
    }
}

#[test]
fn companion_focus_round_trips_preserve_contents_until_tree_movement() {
    use crate::tui::window::{self, CompanionView};
    let source = format!(
        "* First\n{}\n* Second\nsecond body\n",
        "one two three four five six seven eight nine ten ".repeat(80)
    );
    for extension in ["org", "md"] {
        let path = std::path::PathBuf::from(format!("focus-roundtrip.{extension}"));
        let raw = if extension == "md" {
            source.replace("* ", "# ")
        } else {
            source.clone()
        };
        let document = crate::document::OutlineDocument::from_source(
            crate::mode::mode_for(&path),
            &raw,
            &path,
        );
        for width in [100, 54] {
            for shown in [false, true] {
                for exit in [KeyCode::Char('t'), KeyCode::Enter] {
                    let mut app = App::from_document(&document, &path, width, 30);
                    if shown {
                        app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
                        if !app.tree_only() {
                            app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
                        }
                        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
                        app.reflow(width, 30);
                    }
                    app.set_point_row(12);
                    app.top = 7;
                    let origin = app.current_mark();
                    let point = app.cursor;
                    let top = app.top;
                    let header = pere_text::strip_ansi(&app.breadcrumb(40).0);
                    assert!(!header.is_empty());
                    if !app.companion().is_some_and(|tree| tree.shown) {
                        app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
                        assert_eq!(app.tree_focused(), width < 100);
                    }
                    if !app.tree_focused() {
                        app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
                    }
                    window::synchronize_companion(&mut app);
                    assert_eq!((app.cursor, app.top), (point, top));
                    assert_eq!(pere_text::strip_ansi(&app.breadcrumb(40).0), header);
                    app.reflow(width, 30);
                    app.key(KeyEvent::new(exit, KeyModifiers::NONE));
                    app.reflow(width, 30);
                    let returned = app.current_mark().unwrap();
                    let saved = origin.as_ref().unwrap();
                    assert_eq!(returned.exact, saved.exact, "{width}, {shown}, {exit:?}");
                    assert_eq!(
                        (returned.source_line, returned.source_column),
                        (saved.source_line, saved.source_column)
                    );
                    // Rewrapping changes row hints. Reflow retains the viewport
                    // top while deriving the row from the same source byte.
                    assert_eq!(app.top, top);
                    assert_eq!(
                        app.view.row_for_position(
                            app.buffer.prepared_document(),
                            app.source_byte_base,
                            app.source_point().unwrap(),
                        ),
                        Some(app.cursor)
                    );
                    app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
                    assert!(app.tree_focused());
                    app.key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
                    window::synchronize_companion(&mut app);
                    assert_ne!(
                        app.current_mark().map(|mark| mark.source_line),
                        origin.as_ref().map(|mark| mark.source_line)
                    );
                    app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
                    app.reflow(width, 30);
                    let restored = app.current_mark().unwrap();
                    let saved = origin.as_ref().unwrap();
                    assert_eq!(restored.exact, saved.exact);
                    assert_eq!(
                        (restored.source_line, restored.source_column),
                        (saved.source_line, saved.source_column)
                    );
                }
            }
        }
    }
}

#[test]
fn companion_header_marks_focus_without_changing_selected_line_faces() {
    use crate::faces;
    use crate::tui::{
        current_line::cell_background,
        window::{self, CompanionView},
    };
    for extension in ["org", "md"] {
        let raw = if extension == "md" {
            "# First\nbody\n# Second\nbody\n"
        } else {
            "* First\nbody\n* Second\nbody\n"
        };
        let path = Path::new(if extension == "md" {
            "focus.md"
        } else {
            "focus.org"
        });
        let document =
            crate::document::OutlineDocument::from_source(crate::mode::mode_for(path), raw, path);
        for width in [100, 54] {
            let mut app = App::from_document(&document, path, width, 30);
            app.key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
            app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
            if !app.tree_only() {
                app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
            }
            app.reflow(width, 30);
            let mut frame = Canvas::new(width, 30);
            for focused in [true, false, true] {
                window::focus_companion(&mut app, focused, false);
                frame.begin_frame(width, 30);
                app.draw(&mut frame).unwrap();
                let layout = app.frame_layout();
                if let Some(tree) = layout.companion {
                    assert_eq!(
                        frame.row_text(tree.header.y)[..tree.header.width].trim(),
                        "Outline"
                    );
                    assert_eq!(cell_background(&frame, tree.header.y, 1), faces::HEADER.bg);
                    let header_attrs = frame.row(tree.header.y)[1].attrs;
                    assert_eq!(header_attrs & pere_render::Face::BOLD != 0, focused);
                    assert_eq!(header_attrs & pere_render::Face::DIM != 0, !focused);
                    let state = app.companion().unwrap();
                    assert_eq!(
                        cell_background(&frame, tree.body.y + state.cursor - state.top, 1),
                        faces::SELECTED_LINE.bg
                    );
                    assert_eq!(
                        cell_background(
                            &frame,
                            layout.rects.body.y + app.cursor - app.top,
                            layout.rects.body.x
                        ),
                        faces::SELECTED_LINE.bg
                    );
                } else if focused {
                    assert_eq!(frame.row_text(0).trim(), "Outline");
                    assert_eq!(cell_background(&frame, 0, 1), faces::HEADER.bg);
                    assert_eq!(cell_background(&frame, 1, 1), faces::SELECTED_LINE.bg);
                }
            }
            app.pointer_window(Some(false));
            assert!(crate::tui::window::WindowPaint::companion_focused(&app));
            // Painting runs after pointer dispatch restores keyboard targeting.
            app.pointer_window(None);
            frame.begin_frame(width, 30);
            app.draw(&mut frame).unwrap();
            assert_eq!(cell_background(&frame, 0, 1), faces::HEADER.bg);
            assert_ne!(frame.row(0)[1].attrs & pere_render::Face::BOLD, 0);
        }
    }
}

#[test]
fn warm_companion_composition_does_not_allocate() {
    use crate::tui::{Canvas, window};
    for width in [100, 160, 54] {
        let text = (0..40)
            .map(|i| format!("* Heading {i}\nbody\n"))
            .collect::<String>();
        let mut app = App::new(&text, Path::new("pair.org"), width, 30);
        app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
        if !app.tree_only() {
            app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
        }
        app.reflow(width, 30);
        let mut frame = Canvas::new(width, 30);
        for entry in [0, 1, 0, 1] {
            app.tree_cache.as_mut().unwrap().cursor = entry;
            window::synchronize_companion(&mut app);
            frame.begin_frame(width, 30);
            app.draw(&mut frame).unwrap();
        }
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for entry in [0, 1, 0, 1] {
                app.tree_cache.as_mut().unwrap().cursor = entry;
                window::synchronize_companion(&mut app);
                frame.begin_frame(width, 30);
                app.draw(&mut frame).unwrap();
            }
        });
        assert_eq!(allocations, 0);
        let layout = app.frame_layout();
        assert_eq!(frame.row_text(0).contains('│'), width >= 100);
        assert!(frame.row_text(layout.rects.modeline.y).contains("pair.org"));
    }
}

#[test]
fn lazy_document_rows_match_the_whole_tree() {
    let source =
        "* Root\n** TODO Child with *bold* and [[https://example.com][link]]\n*** Deep\n* Last\n";
    for width in [100, 54] {
        let mut app = App::new(source, Path::new("lazy.org"), width, 30);
        app.enter_tree();
        let full = crate::tui::build_tree_outline(
            &app.source,
            app.literals.view(0..app.source.len()),
            app.buffer.prepared_document(),
            &app.outline,
            false,
            crate::render::Decorations::Terminal,
            app.paragraph_layout.headings().keyword_markers,
        );
        assert_eq!(
            app.tree_cache
                .as_ref()
                .unwrap()
                .lines
                .iter()
                .map(|line| pere_text::strip_ansi(line))
                .collect::<Vec<_>>(),
            full.lines
                .iter()
                .map(|line| pere_text::strip_ansi(line))
                .collect::<Vec<_>>()
        );
    }
}

#[test]
fn drawing_after_a_fold_builds_the_visible_tree_rows_once() {
    for width in [100, 54] {
        let source = super::support::large_org_outline(200);
        let mut app = App::new(&source, Path::new("fold-draw.org"), width, 30);
        app.enter_tree();
        let mut canvas = Canvas::new(width, 30);
        app.draw(&mut canvas).unwrap();
        let first = app.outline.iter().find(|item| !item.preamble).unwrap();
        let first = first.offset;
        app.folded.set(first, Some(crate::folds::Fold::Subtree));
        app.reflow(width, 30);
        app.draw(&mut canvas).unwrap();
        let height = crate::tui::window::CompanionView::companion_height(&app);
        let tree = app.tree_cache.as_ref().unwrap();
        assert!(tree.range_end > height);
        assert_eq!(tree.lines.builds, height);
        assert_eq!(tree.lines.batches, 1, "one renderer pass for the rows");
        assert!(tree.lines[height].is_empty(), "offscreen rows stay empty");
        let mark = tree
            .lines
            .iter()
            .position(|line| pere_text::strip_ansi(line).ends_with(" ⤷"));
        assert!(mark.is_some(), "the folded heading shows its marker");
        app.draw(&mut canvas).unwrap();
        let tree = app.tree_cache.as_ref().unwrap();
        assert_eq!((tree.lines.builds, tree.lines.batches), (height, 1));
    }
}

#[test]
fn generated_tree_refresh_maps_unique_selection_and_preview() {
    let old =
        "Preamble\n* First\nbody\n* Parent A\n** Repeated\na\n* Parent B\n** Repeated\nb\n* Tail\n";
    let new = "Preamble enlarged substantially before any heading.\n* First\nbody\n* Parent A\n** Repeated\na\n* Parent B\n** Repeated\nb\n* Tail\n";
    for width in [100, 54] {
        let path = Path::new("generated.org");
        let app = App::new(old, path, width, 30);
        let mut nav = crate::tui::Navigation::new(app, None, false, path.to_owned());
        nav.app.enter_tree();
        let tree = nav.app.tree_cache.as_mut().unwrap();
        tree.cursor = 5;
        tree.top = 3;
        tree.state.previewed = Some(3);
        tree.state.shown = true;
        tree.labels.lines = vec!["stale cached label".to_owned()];
        nav.refresh_generated_content_for_test(
            Projection::generated(new.to_owned(), Vec::new()).into(),
        );
        let tree = nav.app.tree_cache.as_ref().unwrap();
        assert_eq!(
            nav.app.outline[tree.projection.node(tree.cursor).unwrap()].path,
            "Parent B / Repeated"
        );
        assert_eq!(
            nav.app.outline[tree.projection.node(tree.state.previewed.unwrap()).unwrap()].path,
            "Parent A / Repeated"
        );
        assert_eq!(tree.cursor - tree.top, 2);
        assert!(tree.state.shown);
        assert!(tree.labels.lines.iter().all(String::is_empty));
    }
}

#[test]
fn generated_tree_refresh_rejects_ambiguous_and_missing_identity() {
    for (old, new, selected) in [
        (
            "* A\n* Duplicate\n* Duplicate\n",
            "* Inserted\n* A\n* Duplicate\n",
            2,
        ),
        (
            "* A\n* Duplicate\n",
            "* Inserted\n* A\n* Duplicate\n* Duplicate\n",
            1,
        ),
        ("* A\n* Old\n", "* Inserted\n* A\n* Renamed\n", 1),
        ("* A\n* Old\n", "* Inserted\n* A\n", 1),
        (
            "* A\n:PROPERTIES:\n:ID: same\n:END:\n* B\n:PROPERTIES:\n:ID: same\n:END:\n",
            "* Inserted\n* B\n:PROPERTIES:\n:ID: same\n:END:\n",
            1,
        ),
        (
            "* A\n:PROPERTIES:\n:ID: same\n:END:\n",
            "* Inserted\n* A\n:PROPERTIES:\n:ID: same\n:END:\n* B\n:PROPERTIES:\n:ID: same\n:END:\n",
            0,
        ),
    ] {
        let path = Path::new("generated.org");
        let app = App::new(old, path, 100, 30);
        let mut nav = crate::tui::Navigation::new(app, None, false, path.to_owned());
        nav.app.enter_tree();
        let tree = nav.app.tree_cache.as_mut().unwrap();
        tree.cursor = selected;
        tree.state.previewed = Some(selected);
        let offset = tree.offsets[selected];
        nav.refresh_generated_content_for_test(
            Projection::generated(new.to_owned(), Vec::new()).into(),
        );
        let tree = nav.app.tree_cache.as_ref().unwrap();
        let fallback = tree
            .offsets
            .partition_point(|candidate| *candidate <= offset)
            .saturating_sub(1);
        assert_eq!(tree.cursor, fallback);
        assert_eq!(tree.state.previewed, Some(fallback));
    }
}

#[test]
fn tree_identity_matcher_has_bounded_allocations() {
    let names: Vec<_> = (0..2000).map(|n| format!("Heading {n}")).collect();
    let old: Vec<_> = names
        .iter()
        .map(|name| (None, name.as_str(), false))
        .collect();
    let mut checks = 0;
    let (result, allocations) = crate::alloc_count::count_allocations(|| {
        crate::position::unique_matches_checked(&old, &old, [0, 1999].into_iter(), &mut || {
            checks += 1;
            Ok(())
        })
        .unwrap()
    });
    assert_eq!(result, [Some(0), Some(1999)]);
    assert!(checks <= old.len() * 12, "{checks} checks");
    assert!(allocations <= 30, "{allocations} allocations");
}

#[test]
fn generated_tree_refresh_uses_ids_and_preamble_identity() {
    let old = "Front matter\n* Original\n:PROPERTIES:\n:ID: stable\n:END:\nbody\n";
    let new = "Expanded front matter\n* Renamed\n:PROPERTIES:\n:ID: stable\n:END:\nbody\n";
    let path = Path::new("generated.org");
    let app = App::new(old, path, 100, 30);
    let mut nav = crate::tui::Navigation::new(app, None, false, path.to_owned());
    nav.app.enter_tree();
    let tree = nav.app.tree_cache.as_mut().unwrap();
    tree.cursor = 1;
    tree.state.previewed = Some(0);
    nav.refresh_generated_content_for_test(
        Projection::generated(new.to_owned(), Vec::new()).into(),
    );
    let tree = nav.app.tree_cache.as_ref().unwrap();
    assert_eq!(
        nav.app.outline[tree.projection.node(tree.cursor).unwrap()].title(),
        "Renamed"
    );
    assert!(nav.app.outline[tree.projection.node(tree.state.previewed.unwrap()).unwrap()].preamble);
}

#[test]
fn partial_link_rebuild_maps_hidden_tree_nodes_to_visible_ancestors() {
    use crate::document::OutlineDocument;
    use crate::document::mode::ORG_MODE;
    use crate::tui::{Navigation, ScreenSize, link_activation::activate_prepared_position};
    let source =
        "#+STARTUP: overview\n* Earlier\nbody\n* Parent\n** Child\nbody\n*** Grandchild\nbody\n";
    let path = Path::new("partial-startup.org");
    let document = OutlineDocument::from_source(&ORG_MODE, source, path);
    let start = source.find("* Parent").unwrap();
    let app = App::from_document(&document, path, 100, 30).attached_view(
        100,
        30,
        Some(start..source.len()),
    );
    let mut nav = Navigation::new(app, None, false, path.to_owned());
    nav.app.folded = crate::folds::Folds::new();
    nav.app.reflow(100, 30);
    nav.app.enter_tree();
    let tree = nav.app.tree_cache.as_mut().unwrap();
    tree.cursor = 2;
    tree.state.previewed = Some(1);
    let position = document
        .position(source.find("* Earlier").unwrap(), Affinity::Before)
        .unwrap();
    activate_prepared_position(
        &mut nav,
        &position,
        ScreenSize {
            width: 100,
            height: 30,
        },
    )
    .unwrap();
    assert_eq!(nav.app.source_byte_base, 0);
    let tree = nav.app.tree_cache.as_ref().unwrap();
    let selected = tree.projection.node(tree.cursor).unwrap();
    let preview = tree.projection.node(tree.state.previewed.unwrap()).unwrap();
    assert_eq!(nav.app.outline[selected].title(), "Parent");
    assert_eq!(nav.app.outline[preview].title(), "Parent");
    assert!(nav.app.folded.contains(&nav.app.outline[selected].offset));
}
