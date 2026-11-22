//! Presented native-picker rows, zero-panel guards and fallback wheel.

use crate::tui::window::CompanionView;
use crate::tui::{App, Canvas, SearchMode, first_visible_match};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use std::path::Path;

#[test]
fn native_document_panel_uses_presented_rows_and_closed_state_guard() {
    use crate::tui::window::{FrameId, MouseTarget, WindowId};
    let source = (0..40)
        .map(|i| format!("* Heading {i}\nneedle body {i}\n"))
        .collect::<String>();
    let event = |kind, row| MouseEvent {
        kind,
        row: row as u16,
        column: 3,
        modifiers: KeyModifiers::NONE,
    };
    for mode in [SearchMode::Headings, SearchMode::Lines] {
        for (old, current) in [(12, 30), (30, 12)] {
            let mut app = App::new(&source, Path::new("native-panel.org"), 100, old);
            if mode == SearchMode::Headings {
                app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::ALT));
            } else {
                app.start_search(1);
                for ch in "needle".chars() {
                    app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
                }
            }
            crate::tui::SearchSelection::select_index(app.search_mut().unwrap(), 20);
            assert!(app.frame_layout().frame_panel().candidates.height > 0);
            app.reflow(100, current);
            super::support::settle_document_search(&mut app);
            let layout = app.frame_layout();
            let candidates = layout.frame_panel().candidates;
            for offset in [0, candidates.height - 1] {
                crate::tui::SearchSelection::select_index(app.search_mut().unwrap(), 20);
                let first = first_visible_match(
                    crate::tui::SearchSelection::match_count(app.search().unwrap()),
                    crate::tui::SearchSelection::selected_index(app.search().unwrap()),
                    candidates.height,
                );
                app.mouse_in(
                    event(
                        MouseEventKind::Down(MouseButton::Left),
                        candidates.y + offset,
                    ),
                    layout,
                    MouseTarget::Frame(layout.frame),
                );
                assert_eq!(
                    crate::tui::SearchSelection::selected_index(app.search().unwrap()),
                    first + offset,
                    "{mode:?} {old}->{current}"
                );
            }
            for row in [
                layout.frame_panel().prompt.y,
                candidates.y + candidates.height,
                layout.echo.y,
            ] {
                crate::tui::SearchSelection::select_index(app.search_mut().unwrap(), 20);
                let before = (app.cursor, app.top);
                app.mouse_in(
                    event(MouseEventKind::Down(MouseButton::Left), row),
                    layout,
                    MouseTarget::Frame(layout.frame),
                );
                assert_eq!(
                    crate::tui::SearchSelection::selected_index(app.search().unwrap()),
                    20
                );
                assert_eq!((app.cursor, app.top), before);
            }
            crate::tui::SearchSelection::select_index(app.search_mut().unwrap(), 20);
            app.mouse_in(
                event(MouseEventKind::ScrollDown, candidates.y),
                layout,
                MouseTarget::Frame(layout.frame),
            );
            assert_eq!(
                crate::tui::SearchSelection::selected_index(app.search().unwrap()),
                21
            );
            crate::tui::SearchSelection::select_index(app.search_mut().unwrap(), 20);
            app.mouse_in(
                event(MouseEventKind::Down(MouseButton::Left), candidates.y),
                layout,
                MouseTarget::Window(layout.window),
            );
            assert_eq!(
                crate::tui::SearchSelection::selected_index(app.search().unwrap()),
                20
            );
            let mut canvas = Canvas::new(100, 30);
            app.draw_in(&mut canvas, layout).unwrap();
            let search = app.search().unwrap();
            let first = first_visible_match(
                crate::tui::SearchSelection::match_count(search),
                crate::tui::SearchSelection::selected_index(search),
                candidates.height,
            );
            let item = if mode == SearchMode::Lines {
                search.occurrences.at(first).unwrap().row
            } else {
                search.matches[first]
            };
            let expected = if mode == SearchMode::Headings {
                app.outline[item].segments.last().unwrap().1.clone()
            } else {
                app.view.plain_row(item).trim().to_owned()
            };
            assert!(
                canvas
                    .row_text(layout.panel.candidates.y)
                    .contains(&expected)
            );
            app.echo_message = None;
            app.hovered_link = None;
            assert!(
                !app.mouse_in(
                    event(MouseEventKind::Moved, candidates.y),
                    layout,
                    MouseTarget::Frame(layout.frame)
                ),
                "unchanged panel hover does not request a frame"
            );
            app.hovered_link = Some((0, 1, 3));
            app.echo_message = Some(crate::tui::Echo::transient("hover target".into()));
            assert!(app.mouse_in(
                event(MouseEventKind::Moved, candidates.y),
                layout,
                MouseTarget::Frame(layout.frame)
            ));
            assert!(app.hovered_link.is_none());
            assert!(app.echo_message.is_none());
            app.echo_message = Some("persistent notice".to_owned().into());
            assert!(!app.mouse_in(
                event(MouseEventKind::Moved, candidates.y),
                layout,
                MouseTarget::Frame(layout.frame)
            ));
            assert_eq!(app.echo_message.as_deref(), Some("persistent notice"));
            app.set_search(None);
            let before = (app.cursor, app.top, app.echo_message.clone());
            app.mouse_in(
                event(MouseEventKind::Down(MouseButton::Left), candidates.y),
                layout,
                MouseTarget::Frame(layout.frame),
            );
            assert_eq!((app.cursor, app.top, app.echo_message.clone()), before);
            app.top = 0;
            app.mouse_in(
                event(MouseEventKind::ScrollDown, candidates.y),
                layout,
                MouseTarget::Frame(layout.frame),
            );
            assert_eq!(app.top, 1, "closed native state retains ordinary wheel");
            // Identity mismatch never grants another frame's candidate allocation.
            assert!(!layout.panel_input(MouseTarget::Frame(FrameId(99))));
            assert!(!layout.panel_input(MouseTarget::Window(WindowId::FIRST)));
        }
    }
    let mut app = App::new(&source, Path::new("native-wheel.org"), 100, 12);
    let layout = app.frame_layout();
    app.mouse_in(
        event(MouseEventKind::ScrollDown, layout.echo.y),
        layout,
        MouseTarget::Frame(layout.frame),
    );
    assert_eq!(app.top, 1, "ordinary document wheel remains unbounded");
}

#[test]
fn native_document_zero_panel_never_selects_or_body_clicks() {
    let source = (0..30)
        .map(|i| format!("* Heading {i}\nneedle {i}\n"))
        .collect::<String>();
    let mut app = App::new(&source, Path::new("zero-native.org"), 100, 30);
    app.start_search(1);
    for ch in "needle".chars() {
        app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    let mut layout = app.frame_layout();
    layout.panel.candidates.height = 0;
    for empty in [false, true] {
        if empty {
            app.search_mut().unwrap().matches.clear();
        }
        for kind in [
            MouseEventKind::Down(MouseButton::Left),
            MouseEventKind::ScrollDown,
        ] {
            let before = (app.cursor, app.top, app.search().unwrap().selected);
            app.mouse_in(
                MouseEvent {
                    kind,
                    row: layout.frame_panel().candidates.y as u16,
                    column: 3,
                    modifiers: KeyModifiers::NONE,
                },
                layout,
                crate::tui::window::MouseTarget::Frame(layout.frame),
            );
            assert_eq!(
                (app.cursor, app.top, app.search().unwrap().selected),
                before
            );
        }
    }
}

#[test]
fn native_document_mark_fallback_keeps_native_selection_and_wheel_policy() {
    use crate::tui::{
        ScreenSize,
        mark_picker::{Action, MarkPicker, Ring},
        navigation::Navigation,
        window::{BodyMinimum, LayoutRequest, MouseTarget, PanelSpace, ResponsivePolicy},
    };
    let source = (0..40)
        .map(|i| format!("* Heading {i}\nneedle {i}\n"))
        .collect::<String>();
    let screen = ScreenSize {
        width: 100,
        height: 30,
    };
    let mut app = App::new(&source, Path::new("native-marks.org"), 100, 30);
    app.start_search(1);
    for ch in "needle".chars() {
        app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    app.search_mut().unwrap().selected = 20;
    let mut nav = Navigation::new(app, None, false, Path::new("native-marks.org").to_owned());
    let document = crate::document::OutlineDocument::org(&source);
    let mut picker = Box::new(MarkPicker::new(&nav, &document, Ring::Buffer));
    picker.matches.clear();
    let layout = ResponsivePolicy::resolve(LayoutRequest::for_screen(
        screen,
        PanelSpace::exact(true, 12),
        BodyMinimum(1),
        false,
    ));
    for (row, target, scrolls) in [
        (
            layout.frame_panel().prompt.y,
            MouseTarget::Frame(layout.frame),
            false,
        ),
        (
            layout.frame_panel().candidates.y,
            MouseTarget::Frame(layout.frame),
            false,
        ),
        (
            layout
                .mouse_body(MouseTarget::Window(layout.window))
                .unwrap()
                .y,
            MouseTarget::Window(layout.window),
            true,
        ),
    ] {
        nav.app.top = 0;
        let input = crossterm::event::Event::Mouse(MouseEvent {
            kind: MouseEventKind::ScrollDown,
            row: row as u16,
            column: 3,
            modifiers: KeyModifiers::NONE,
        });
        picker = match picker.handle_in(input, &mut nav, screen, layout, Some(target)) {
            Action::Keep(picker) => picker,
            _ => panic!("wheel keeps picker"),
        };
        assert_eq!(nav.app.search().unwrap().selected, 20);
        assert_eq!(nav.app.top, usize::from(scrolls));
    }
    nav.app.set_search(None);
    nav.app.top = 0;
    picker.handle_in(
        crossterm::event::Event::Mouse(MouseEvent {
            kind: MouseEventKind::ScrollDown,
            row: layout.frame_panel().prompt.y as u16,
            column: 3,
            modifiers: KeyModifiers::NONE,
        }),
        &mut nav,
        screen,
        layout,
        Some(MouseTarget::Frame(layout.frame)),
    );
    assert_eq!(
        nav.app.top, 1,
        "ordinary Mark fallback wheel stays unbounded"
    );
    nav.app.enter_tree();
    let before = nav.app.tree_cache.as_ref().unwrap().top;
    nav.app.picker_wheel(
        MouseEvent {
            kind: MouseEventKind::ScrollDown,
            row: layout.frame_panel().prompt.y as u16,
            column: 3,
            modifiers: KeyModifiers::NONE,
        },
        layout,
        MouseTarget::Frame(layout.frame),
    );
    assert_eq!(nav.app.tree_cache.as_ref().unwrap().top, before + 1);
    nav.app
        .key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
    for ch in "Heading".chars() {
        nav.app
            .key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    assert!(nav.app.tree_search().is_some());
    nav.app.tree_cache.as_mut().unwrap().top = 0;
    let selected = nav.app.tree_search().unwrap().selected;
    nav.app.mouse_in(
        MouseEvent {
            kind: MouseEventKind::ScrollDown,
            row: layout.frame_panel().prompt.y as u16,
            column: 3,
            modifiers: KeyModifiers::NONE,
        },
        layout,
        MouseTarget::Frame(layout.frame),
    );
    assert_eq!(nav.app.tree_cache.as_ref().unwrap().top, 1);
    assert_eq!(
        nav.app.tree_search().unwrap().selected,
        selected,
        "document tree wheel retains its scroll policy"
    );
}
