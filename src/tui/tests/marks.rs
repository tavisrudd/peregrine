//! Exact wrapped marks, fold return and peer fold authority.

use super::support::{app, land_stage, outline_offset};
use crate::document::mode::{MARKDOWN_MODE, ORG_MODE};
use crate::folds::Folds;
use crate::tui::App;
use crate::tui::buffer::CommandEffects;
use crate::tui::keymap::{Command as ViewCommand, Keymap, Mode, Resolution};
use crate::tui::motion::PointMotion;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use std::path::Path;

#[test]
fn document_mark_insertion_retains_viewport_rows_and_newest_locations() {
    let source = include_str!("../../../docs/context/org-links.org");
    let mut app = App::new(source, Path::new("org-links.org"), 80, 24);
    let first = app.mark_for_line(2, 0, 3).unwrap();
    let mut scrolled = first.clone();
    scrolled.screen_offset = 8;
    app.push_mark(first.clone());
    app.push_mark(scrolled.clone());
    assert_eq!(
        app.buffer.marks().snapshot(),
        vec![first.clone(), scrolled.clone()]
    );

    let mut wrapped = first.clone();
    wrapped.visual_row += 1;
    app.push_mark(wrapped.clone());
    assert_eq!(
        app.buffer.marks().snapshot(),
        vec![first, scrolled, wrapped]
    );

    app.buffer.marks().clear();
    for line in 1..=65 {
        app.push_mark(app.mark_for_line(line, 0, 0).unwrap());
    }
    let retained = app.buffer.marks().snapshot();
    assert_eq!(retained.len(), 17);
    assert_eq!(retained.first().unwrap().source_line, 49);
    assert_eq!(retained.last().unwrap().source_line, 65);
}

#[test]
fn mark_ring_pops_jumps_in_order_without_recording_scrolls() {
    let source = (0..40)
        .map(|index| format!("* Heading {index}\nBody {index}.\n"))
        .collect::<String>();
    let mut app = App::new(&source, Path::new("x.org"), 80, 12);
    app.key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    app.key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE));
    assert!(app.buffer.marks().is_empty());
    let first = app.current_mark().unwrap();
    app.key(KeyEvent::new(KeyCode::Char('G'), KeyModifiers::SHIFT));
    assert_eq!(*app.buffer.marks(), vec![first.clone()]);
    let second = app.current_mark().unwrap();
    app.key(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE));
    assert_eq!(*app.buffer.marks(), vec![first.clone(), second.clone()]);
    app.named_input_command(ViewCommand::PopMark);
    assert_eq!(app.current_mark().unwrap().source_line, second.source_line);
    app.named_input_command(ViewCommand::PopMark);
    assert_eq!(app.current_mark(), Some(first.clone()));
    assert_eq!(app.buffer.marks().snapshot(), vec![first.clone(), second]);
}

#[test]
fn heading_keys_push_marks_only_when_the_point_moves() {
    let source = "* Root\n** First\n*** Grandchild\n** Second\n* Elsewhere\n";
    let mut app = App::new(source, Path::new("x.org"), 80, 12);
    let press = |app: &mut App, key| {
        app.key(KeyEvent::new(KeyCode::Char(key), KeyModifiers::NONE));
    };
    for (key, expected) in [('k', 1), ('k', 2), ('u', 3), ('l', 4), ('h', 5), ('j', 6)] {
        press(&mut app, key);
        assert_eq!(app.buffer.marks().len(), expected, "key {key}");
    }
    press(&mut app, 'u');
    assert_eq!(app.buffer.marks().len(), 6);
    app.named_input_command(ViewCommand::PopMark);
    assert_eq!(app.heading_at_cursor().unwrap().title, "First");
}

#[test]
fn clicking_content_line_pushes_mark_but_scrolling_does_not() {
    let mut app = App::new("* First\nBody.\n* Second\n", Path::new("x.org"), 80, 12);
    let origin = app.current_mark().unwrap();
    let click = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 0,
        row: app.screen_row(2) as u16,
        modifiers: KeyModifiers::NONE,
    };
    assert!(app.mouse(click));
    assert_eq!(*app.buffer.marks(), vec![origin.clone()]);
    assert!(app.mouse(click));
    assert_eq!(*app.buffer.marks(), vec![origin.clone()]);
    assert!(app.mouse(MouseEvent {
        kind: MouseEventKind::ScrollUp,
        ..click
    }));
    assert_eq!(*app.buffer.marks(), vec![origin.clone()]);
    app.named_input_command(ViewCommand::PopMark);
    assert_eq!(app.current_mark(), Some(origin));
}

#[test]
fn accepted_search_and_tree_jump_push_marks_but_cancel_does_not() {
    let mut app = app();
    let origin = app.current_mark().unwrap();
    app.start_search(1);
    for ch in "berry".chars() {
        app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    let epoch = app.cursor_visibility.motion_epochs().0;
    app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(app.cursor_visibility.motion_epochs().0 > epoch);
    assert_eq!(*app.buffer.marks(), vec![origin.clone()]);
    assert!(!app.buffer.marks().active());
    assert_eq!(app.buffer.marks().last(), Some(origin.clone()));
    app.named_input_command(ViewCommand::PopMark);
    assert_eq!(app.current_mark(), Some(origin.clone()));

    app.start_search(1);
    app.key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
    app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert_eq!(app.buffer.marks().snapshot(), vec![origin.clone()]);

    app.enter_tree();
    app.tree_key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE));
    app.tree_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(*app.buffer.marks(), vec![origin.clone(), origin.clone()]);
    app.named_input_command(ViewCommand::PopMark);
    assert_eq!(app.current_mark(), Some(origin.clone()));

    app.start_outline_search();
    for ch in "Second".chars() {
        app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(
        *app.buffer.marks(),
        vec![origin.clone(), origin.clone(), origin.clone()]
    );
    app.named_input_command(ViewCommand::PopMark);
    assert_eq!(app.current_mark(), Some(origin));
}

#[test]
fn mark_pop_restores_wrapped_row_screen_offset_and_reveals_fold() {
    let source = format!(
        "* Parent\n** Child\n{}\n* Later\n{}",
        "word ".repeat(45),
        (0..30)
            .map(|index| format!("line {index}\n"))
            .collect::<String>()
    );
    let mut app = App::new(&source, Path::new("x.org"), 35, 12);
    let wrapped = app
        .view
        .source_lines
        .iter()
        .enumerate()
        .filter_map(|(row, line)| (*line == Some(3)).then_some(row))
        .collect::<Vec<_>>();
    assert!(wrapped.len() > 2);
    app.set_point_row(wrapped[2]);
    app.top = app.cursor.saturating_sub(2);
    let mark = app.current_mark().unwrap();
    app.key(KeyEvent::new(KeyCode::Char('G'), KeyModifiers::SHIFT));
    app.folded.insert(app.outline[0].offset);
    app.reflow(app.width, app.height);
    app.named_input_command(ViewCommand::PopMark);
    assert_eq!(app.current_mark(), Some(mark.clone()));
    assert!(!app.folded.contains(&app.outline[0].offset));
    assert_eq!(
        app.link_flash.as_ref().map(|pulse| pulse.line),
        Some(mark.source_line)
    );
    assert_eq!(
        app.link_flash.as_ref().map(|pulse| pulse.needle.as_str()),
        Some("")
    );
}

#[test]
fn mark_and_cursor_keep_wrapped_position_across_staged_render() {
    let prefix = format!("* Root\n{}\n", "word ".repeat(45));
    let source = format!("{prefix}* Later\n{}", "Later body.\n".repeat(30));
    let document = crate::document::OutlineDocument::from_source(
        &crate::document::mode::ORG_MODE,
        &source,
        Path::new("x.org"),
    );
    let mut app = App::from_document(
        &document.section(0..prefix.len()),
        Path::new("x.org"),
        35,
        12,
    );
    let wrapped: Vec<_> = app
        .view
        .source_lines
        .iter()
        .enumerate()
        .filter_map(|(row, line)| (*line == Some(2)).then_some(row))
        .collect();
    assert!(wrapped.len() > 2);
    app.set_point_row(wrapped[2]);
    app.top = app.cursor.saturating_sub(1);
    let mark = app.current_mark().unwrap();
    app.push_mark(mark.clone());
    app.adopt_stage(App::from_document(&document, Path::new("x.org"), 35, 12));
    assert_eq!(app.current_mark(), Some(mark.clone()));
    app.move_point(1);
    assert!(app.pop_mark());
    assert_eq!(app.current_mark(), Some(mark));
}

#[test]
fn section_update_keeps_absolute_structural_mark() {
    let earlier = "* Earlier\nEarlier body.\n".repeat(50);
    let section = format!("* Target\n{}\n* After\nBody.\n", "word ".repeat(40));
    let source = format!("{earlier}{section}");
    let full = App::new(&source, Path::new("x.org"), 35, 12);
    let mut app = full.attached_view(35, 12, Some(earlier.len()..source.len()));
    let wrapped: Vec<_> = app
        .view
        .source_lines
        .iter()
        .enumerate()
        .filter_map(|(row, line)| (*line == Some(2)).then_some(row))
        .collect();
    app.set_point_row(wrapped[2]);
    let mark = app.current_mark().unwrap();
    assert_eq!(mark.heading_offset, Some(earlier.len()));
    assert_eq!(mark.line_in_heading, 1);
    app.push_mark(mark.clone());
    let prepared = crate::tui::spawn_view_update(&app).recv().unwrap();
    app.adopt_stage(prepared);
    assert_eq!(app.source_byte_base, earlier.len());
    assert_eq!(app.source_line_base, earlier.lines().count());
    assert_eq!(app.current_mark().unwrap().visual_row, mark.visual_row);
    app.adopt_stage(App::new(&source, Path::new("x.org"), 35, 12));
    assert_eq!(app.source_byte_base, 0);
    assert_eq!(app.current_mark().unwrap().source_line, mark.source_line);
    app.move_point(1);
    assert!(app.pop_mark());
    assert_eq!(app.current_mark().unwrap().source_line, mark.source_line);
    assert_eq!(app.current_mark().unwrap().visual_row, mark.visual_row);
}

#[test]
fn mark_pop_reveals_comment_hidden_after_mark_was_saved() {
    let source = "* First\nBody.\n* COMMENT Hidden\nSecret.\n* Last\n";
    let mut app = App::new_with_view(
        source,
        &crate::document::mode::ORG_MODE,
        Path::new("x.org"),
        80,
        12,
        true,
        Folds::new(),
    );
    app.set_point_row(
        app.view
            .source_lines
            .iter()
            .position(|line| *line == Some(4))
            .unwrap(),
    );
    let mark = app.current_mark().unwrap();
    app.push_mark(mark);
    app.show_drawers = false;
    app.outline = std::sync::Arc::new(crate::tui::outline_items(&app.source, false));
    app.reflow(app.width, app.height);
    assert!(!app.view.source_lines.contains(&Some(4)));
    assert!(app.pop_mark());
    assert!(app.show_drawers);
    assert_eq!(app.current_mark().unwrap().source_line, 4);
}

#[test]
fn b_after_fold_keeps_the_mark_local_and_tab_restores_the_fold() {
    let mut app = App::new(
        "* Parent\n** Child\nChild body.\n* Later\n",
        Path::new("x.org"),
        80,
        12,
    );
    app.move_point(2);
    let before = app.current_mark().unwrap();
    let saved = crate::tui::FoldReturn {
        exact: app.source_point().cloned(),
        heading_line: 2,
        point_line: before.source_line,
        visual_row: before.visual_row,
        screen_offset: before.screen_offset,
    };
    app.set_fold(Some(true));
    let folded = app.folded.clone();
    assert!(
        !app.pop_mark(),
        "folding does not manufacture a buffer mark"
    );
    assert_eq!(app.folded, folded, "local pop does not undo the fold");
    app.named_input_command(ViewCommand::ToggleFold);
    crate::tui::restore_fold_point(&mut app, &saved);
    assert_eq!(app.current_mark(), Some(before));
    assert!(app.buffer.marks().is_empty());
}

#[test]
fn local_mark_pop_stays_resolved_across_a_resize_stage() {
    use crate::tui::{
        ScreenSize, navigation::Navigation, run_visibility_command, run_waiting_command,
        spawn_view_update,
    };
    let source = format!(
        "* Parent\n** Child\n{}\n* Later\n{}",
        "word ".repeat(30),
        "Later body. ".repeat(7000)
    );
    let path = Path::new("fold-return.org");
    let document = crate::document::OutlineDocument::from_source(
        &crate::document::mode::ORG_MODE,
        &source,
        path,
    );
    let mut app = App::new(&source, path, 25, 12);
    let wrapped: Vec<_> = app
        .view
        .source_lines
        .iter()
        .enumerate()
        .filter_map(|(row, line)| (*line == Some(3)).then_some(row))
        .collect();
    assert!(wrapped.len() > 2);
    app.set_point_row(wrapped[2]);
    app.top = app.cursor.saturating_sub(1);
    let before = app.current_mark().unwrap();
    let saved = crate::tui::FoldReturn {
        exact: app.source_point().cloned(),
        heading_line: 2,
        point_line: before.source_line,
        visual_row: before.visual_row,
        screen_offset: before.screen_offset,
    };
    app.set_fold(Some(true));
    let folded_point = app.current_mark().unwrap();
    let mut nav = Navigation::new(app, None, false, path.to_owned());
    nav.fold_return = Some(saved.clone());
    nav.app.buffer.marks().push(before.clone());
    nav.app.record_resize(54, 12);
    nav.stage_rx = Some(spawn_view_update(&nav.app));
    let folded = nav.app.folded.clone();
    let marks = nav.app.buffer.marks().snapshot();
    let mut screen = ScreenSize {
        width: 54,
        height: 12,
    };

    assert_eq!(
        run_visibility_command(
            &mut nav,
            &document,
            None,
            ViewCommand::PopMark,
            screen,
            None
        ),
        None
    );
    assert_eq!(
        nav.stage_wait.map(|d| d.command),
        Some(ViewCommand::PopMark)
    );
    assert_eq!(nav.app.folded, folded);
    assert_eq!(nav.app.buffer.marks().snapshot(), marks);
    assert_eq!(nav.app.current_mark(), Some(folded_point));

    land_stage(&mut nav);
    let (ran, key) = run_waiting_command(&mut nav, &document, None, screen);
    assert!(ran);
    assert_eq!(key, Some((ViewCommand::PopMark, None)));
    assert!(nav.app.named_input_command(ViewCommand::PopMark));
    assert!(!nav.app.folded.contains(&outline_offset(&nav.app, "Child")));
    // Local mark landing reveals its target directly after the stage barrier.
    assert!(nav.stage_rx.is_none());
    let restored = nav.app.current_mark().unwrap();
    assert_eq!(restored.exact, before.exact);
    assert_eq!(
        (
            restored.source_line,
            restored.source_column,
            restored.screen_offset
        ),
        (
            before.source_line,
            before.source_column,
            before.screen_offset
        )
    );
    assert_eq!(
        nav.app.view.row_for_position(
            nav.app.buffer.prepared_document(),
            nav.app.source_byte_base,
            nav.app.source_point().unwrap(),
        ),
        Some(nav.app.cursor)
    );
    assert_eq!(nav.app.buffer.marks().snapshot(), marks);

    // A normal mark pop remains the named command's ordinary action.
    screen.width = 50;
    nav.app.record_resize(50, 12);
    nav.stage_rx = Some(spawn_view_update(&nav.app));
    assert_eq!(
        run_visibility_command(
            &mut nav,
            &document,
            None,
            ViewCommand::PopMark,
            screen,
            None
        ),
        None
    );
    assert_eq!(
        nav.stage_wait.map(|d| d.command),
        Some(ViewCommand::PopMark)
    );
    assert_eq!(nav.app.buffer.marks().snapshot(), marks);
    land_stage(&mut nav);
    let (ran, mark_event) = run_waiting_command(&mut nav, &document, None, screen);
    assert!(ran);
    let Some((command, original_key)) = mark_event else {
        panic!("ordinary mark pop should delegate its named action");
    };
    assert_eq!(command, ViewCommand::PopMark);
    assert_eq!(original_key, None);
    assert!(nav.app.named_input_command(command));
    assert_eq!(nav.app.buffer.marks().snapshot(), marks);
}

#[test]
fn pop_mark_uses_canonical_peer_folds_without_reflowing_the_held_point() {
    use crate::tui::{
        ScreenSize, navigation::Navigation, run_visibility_command, run_waiting_command,
        spawn_view_update,
    };
    let source = format!(
        "* Parent\n** Child\n{}\n* Later\n{}",
        "word ".repeat(30),
        "Later body. ".repeat(7000)
    );
    let path = Path::new("peer-fold-return.org");
    let document = crate::document::OutlineDocument::from_source(
        &crate::document::mode::ORG_MODE,
        &source,
        path,
    );
    let mut app = App::new(&source, path, 25, 12);
    let wrapped: Vec<_> = app
        .view
        .source_lines
        .iter()
        .enumerate()
        .filter_map(|(row, line)| (*line == Some(3)).then_some(row))
        .collect();
    assert!(wrapped.len() > 2);
    app.set_point_row(wrapped[2]);
    app.top = app.cursor.saturating_sub(1);
    let saved_point = app.current_mark().unwrap();
    let child = outline_offset(&app, "Child");
    let saved = crate::tui::FoldReturn {
        exact: app.source_point().cloned(),
        heading_line: 2,
        point_line: saved_point.source_line,
        visual_row: saved_point.visual_row,
        screen_offset: saved_point.screen_offset,
    };
    app.set_fold(Some(true));
    let folded_point = app.current_mark().unwrap();
    let mut nav = Navigation::new(app, None, false, path.to_owned());
    nav.fold_return = Some(saved.clone());
    nav.app.buffer.marks().push(saved_point);
    let mut peer = nav.app.attached_view(25, 12, None);
    assert!(peer.folded.contains(&child));

    // A peer opening the entry changes canonical policy before this view
    // has refreshed its old projection.
    peer.folded.remove(&child);
    peer.reflow(25, 12);
    assert!(nav.app.folded.contains(&child));
    assert_eq!(nav.app.current_mark(), Some(folded_point.clone()));

    // A peer closing it makes the same saved fold return eligible again.
    peer.folded.insert(child);
    peer.reflow(25, 12);
    assert!(nav.app.buffer.shared_state().contains_fold(child));
    assert_eq!(nav.app.current_mark(), Some(folded_point.clone()));

    // Resolve an ordinary pop while canonical folds show the entry open.
    peer.folded.remove(&child);
    peer.reflow(25, 12);
    nav.app.record_resize(54, 12);
    nav.stage_rx = Some(spawn_view_update(&nav.app));
    let marks = nav.app.buffer.marks().snapshot();
    let screen = ScreenSize {
        width: 54,
        height: 12,
    };
    assert_eq!(
        run_visibility_command(
            &mut nav,
            &document,
            None,
            ViewCommand::PopMark,
            screen,
            None
        ),
        None
    );
    assert_eq!(
        nav.stage_wait.map(|d| d.command),
        Some(ViewCommand::PopMark)
    );
    assert_eq!(nav.app.buffer.marks().snapshot(), marks);
    assert_eq!(nav.app.current_mark(), Some(folded_point));

    // A later peer edit cannot reinterpret the already queued command.
    peer.folded.insert(child);
    peer.reflow(25, 12);
    land_stage(&mut nav);
    let (ran, event) = run_waiting_command(&mut nav, &document, None, screen);
    assert!(ran);
    let Some((command, original_key)) = event else {
        panic!("the resolved ordinary pop should retain its named action");
    };
    assert_eq!(command, ViewCommand::PopMark);
    assert_eq!(original_key, None);
    assert_eq!(nav.app.buffer.marks().snapshot(), marks);
    assert!(nav.app.named_input_command(command));
    assert_eq!(nav.app.buffer.marks().snapshot(), marks);
}

#[test]
fn fold_return_restores_wrapped_visual_row() {
    let source = format!(
        "* Parent\n** Child\n{}\n* Later\n{}",
        "word ".repeat(30),
        "Later body.\n".repeat(20)
    );
    let mut app = App::new(&source, Path::new("x.org"), 25, 12);
    let wrapped: Vec<_> = app
        .view
        .source_lines
        .iter()
        .enumerate()
        .filter_map(|(row, line)| (*line == Some(3)).then_some(row))
        .collect();
    assert!(wrapped.len() > 2);
    app.set_point_row(wrapped[2]);
    app.top = app.cursor.saturating_sub(1);
    let before = app.current_mark().unwrap();
    let saved = crate::tui::FoldReturn {
        exact: app.source_point().cloned(),
        heading_line: 2,
        point_line: before.source_line,
        visual_row: before.visual_row,
        screen_offset: before.screen_offset,
    };
    app.set_fold(Some(true));
    app.set_fold(Some(false));
    crate::tui::restore_fold_point(&mut app, &saved);
    assert_eq!(app.current_mark(), Some(before));
}

#[test]
fn mark_pop_from_tree_returns_to_saved_contents() {
    let mut app = app();
    app.move_point(1);
    let origin = app.current_mark().unwrap();
    app.key(KeyEvent::new(KeyCode::Char('G'), KeyModifiers::SHIFT));
    app.enter_tree();
    app.named_input_command(ViewCommand::PopMark);
    assert!(!app.tree_only());
    assert_eq!(app.current_mark(), Some(origin));
}

#[test]
fn background_view_replacement_keeps_mark_ring() {
    let source = "* First\nBody.\n** Child\nMore body.\n* Second\nFinal body.\n";
    let mut app = App::new(source, Path::new("x.org"), 80, 24);
    app.move_point(1);
    let origin = app.current_mark().unwrap();
    app.key(KeyEvent::new(KeyCode::Char('G'), KeyModifiers::SHIFT));
    app.adopt_stage(App::from_document(
        app.buffer.prepared_document(),
        Path::new("x.org"),
        80,
        24,
    ));
    assert_eq!(*app.buffer.marks(), vec![origin.clone()]);
    app.named_input_command(ViewCommand::PopMark);
    assert_eq!(app.current_mark(), Some(origin));
}

#[test]
fn rebound_pop_mark_and_unbound_b_in_document_and_tree() {
    for mode in [&ORG_MODE, &MARKDOWN_MODE] {
        for tree in [true, false] {
            let mut app = app();
            app.move_point(1);
            let origin = app.current_mark().unwrap();
            app.push_mark(origin.clone());
            app.move_point(1);
            if tree {
                app.enter_tree();
            }
            let point = app.current_mark();
            let marks = app.buffer.marks().snapshot();
            let key = KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE);
            let mut map = Keymap::default();
            map.bind_kbd("z", ViewCommand::PopMark).unwrap();
            map.set_modes(mode, if tree { &[Mode::Tree] } else { &[] });
            assert_eq!(map.feed(key), Resolution::Unbound);
            assert!(!if tree {
                app.tree_key(key)
            } else {
                app.key(key)
            });
            assert_eq!(app.current_mark(), point);
            assert_eq!(app.buffer.marks().snapshot(), marks);
            assert_eq!(app.tree_only(), tree);

            let rebound = KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE);
            let Resolution::Command(command) = map.feed(rebound) else {
                panic!("rebound pop-mark did not resolve");
            };
            assert_eq!(command, ViewCommand::PopMark);
            assert!(app.named_input_command(command));
            assert_eq!(app.current_mark(), Some(origin));
        }
    }
}
