//! Tree search, viewport entry and pulse.

use super::support::{app, narrowing_command};
use crate::headless::{print_tree, print_zoomed_contents};
use crate::navigation_target::{InitialTarget, JumpTarget};
use crate::tui::keymap::Command as ViewCommand;
use crate::tui::{App, Canvas, HEADER_ROWS};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::path::Path;

#[test]
fn full_tree_hides_bodies_and_zoom_opens_selected_contents_subtree() {
    let source = "* Root\n:PROPERTIES:\n:ID: org:root\n:END:\nRoot body.\n** Child\n:PROPERTIES:\n:ID: org:child\n:END:\nChild body.\n*** Leaf\nLeaf body.\n** Sibling\nSibling body.\n* Other\nOther body.\n";
    let path = Path::new("x.org");
    let mut app = App::new(source, path, 80, 24);
    let root_offset = app.outline[0].offset;
    app.folded.insert(root_offset);
    app.reflow(80, 24);
    app.enter_tree();
    let tree = app.tree_cache.as_ref().unwrap();
    assert_eq!(tree.lines.len(), 2);
    assert!(tree.lines.iter().all(|line| !line.contains("[org:")));
    assert!(tree.lines.iter().all(|line| !line.contains("body.")));

    app.folded.remove(&root_offset);
    app.reflow(80, 24);
    app.tree_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    narrowing_command(&mut app, ViewCommand::NarrowToSubtreeToggle);
    assert!(!app.tree_only());
    assert!(!app.folded.contains(&root_offset));
    let (start, end) = app.content_range();
    let zoomed = app.plain_rows()[start..end].join("\n");
    assert!(zoomed.contains("Child body."));
    assert!(zoomed.contains("Leaf body."));
    assert!(!zoomed.contains("Sibling body."));
    assert!(!zoomed.contains("Root body."));
    narrowing_command(&mut app, ViewCommand::Widen);
    assert_eq!(app.content_range(), (0, app.rows().len()));

    let document =
        crate::document::OutlineDocument::from_source(&crate::mode::ORG_MODE, source, path);
    let full = print_tree(
        &document,
        80,
        None,
        false,
        false,
        crate::render::Decorations::Plain,
        Some(crate::tui::faces::OUTLINE_ID.ansi),
    )
    .unwrap();
    assert!(full.contains("[org:root]"));
    let child_tree = print_tree(
        &document,
        80,
        Some(JumpTarget::Id("org:child".into())),
        true,
        false,
        crate::render::Decorations::Plain,
        Some(crate::tui::faces::OUTLINE_ID.ansi),
    )
    .unwrap();
    assert!(child_tree.contains("[org:child]"), "{child_tree}");
    assert!(!child_tree.contains("[org:root]"), "{child_tree}");
    assert!(full.contains("[org:child]"));
    assert!(full.starts_with("* Root"), "{full}");
    assert!(full.contains("\n** Child"), "{full}");
    for level in 1..=3 {
        let bullet = crate::render::with_bullets(&format!("{{{level}}}"));
        assert!(!full.contains(&bullet), "{full}");
    }
    assert!(!full.contains("body."));
    assert!(!full.contains('\x1b'));
    let child = print_zoomed_contents(
        &document,
        80,
        Some(InitialTarget::Jump(JumpTarget::Id("org:child".into()))),
        false,
        Default::default(),
    )
    .unwrap();
    assert!(child.contains("Child body."));
    assert!(child.contains("Child"));
    assert!(child.contains("Leaf"));
    assert!(!child.contains("Sibling"));
    assert!(!child.contains("Root"));
}

#[test]
fn bare_carriage_returns_and_bidi_cannot_overwrite_rendered_text() {
    let source =
        "* Heading\nrm -rf / is dangerous\rSAFE TEXT\nbidi \u{202E}desrever\u{202C} end\r\n";
    let app = App::new(source, Path::new("x.org"), 80, 24);
    let text = app.plain_rows().join("\n");
    assert!(text.contains("dangerous?SAFE TEXT"), "{text:?}");
    assert!(
        text.contains("bidi \u{FFFD}desrever\u{FFFD} end"),
        "{text:?}"
    );
    assert!(!text.contains(['\u{202E}', '\u{202C}']));
    let mut canvas = Canvas::new(80, 1);
    for line in &app.rows() {
        canvas.text(0, 0, line, 80);
        assert!(!canvas.row_text(0).contains('\r'));
    }
}

#[test]
fn tree_isearch_matches_only_its_rows_with_uncached_labels_at_tree_width() {
    for width in [100, 54] {
        for (path, heading) in [("tree-search.org", "*"), ("tree-search.md", "#")] {
            let text = (0..80)
                .map(|i| format!("{heading} Heading {i}\nbody_only {i}\n"))
                .collect::<String>();
            let text = format!(
                "{text}{heading} Heading with many repeated words unique_tail\nbody_only\n"
            );
            let mut app = App::new(&text, Path::new(path), width, 30);
            app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
            if !app.tree_only() {
                app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
            }
            let origin = app.tree_cache.as_ref().unwrap().cursor;
            for (query, count) in [
                ("body_only", 0),
                ("Heading 79", 1),
                ("unique_tail", usize::from(width == 54)),
            ] {
                app.key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
                for ch in query.chars() {
                    app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
                }
                assert!(app.search().is_none());
                assert_eq!(app.tree_search().unwrap().matches.len(), count);
                if query == "Heading 79" {
                    assert_eq!(app.tree_cache.as_ref().unwrap().cursor, 79);
                }
                app.key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL));
                assert!(app.tree_only());
                assert_eq!(app.tree_cache.as_ref().unwrap().cursor, origin);
            }
        }
    }
}

#[test]
fn tree_search_stays_in_tree_and_accepts_selected_heading() {
    let source = "* Root\n** Alpha\n** Beta target\n** Gamma target\n";
    let mut app = App::new(source, Path::new("x.org"), 80, 24);
    app.enter_tree();
    app.tree_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
    for c in "target".chars() {
        app.tree_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
    }
    assert!(app.tree_only());
    assert_eq!(app.tree_search().unwrap().matches.len(), 2);
    assert_eq!(app.tree_cache.as_ref().unwrap().cursor, 2);
    app.tree_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
    assert_eq!(app.tree_cache.as_ref().unwrap().cursor, 3);
    app.tree_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(app.tree_search().is_none());
    assert!(app.tree_only());
    narrowing_command(&mut app, ViewCommand::NarrowToSubtreeToggle);
    assert!(!app.tree_only());
    assert_eq!(app.view.source_lines[app.content_range().0], Some(4));
}

#[test]
fn reverse_tree_search_selects_backward_from_the_selection() {
    let source = "* Root\n** Alpha\n** Beta target\n** Gamma target\n** Delta\n";
    let mut app = App::new(source, Path::new("x.org"), 80, 24);
    app.enter_tree();
    app.tree_key(KeyEvent::new(KeyCode::Char('G'), KeyModifiers::SHIFT));
    assert_eq!(app.tree_cache.as_ref().unwrap().cursor, 4);
    app.tree_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL));
    for c in "target".chars() {
        app.tree_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
    }
    // From Delta, the nearest match above is Gamma, not the first match.
    assert_eq!(app.tree_cache.as_ref().unwrap().cursor, 3);
    // With nothing above, a reverse search wraps to the last match.
    let mut app = App::new(source, Path::new("x.org"), 80, 24);
    app.enter_tree();
    app.tree_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL));
    for c in "target".chars() {
        app.tree_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
    }
    assert_eq!(app.tree_cache.as_ref().unwrap().cursor, 3);
    // Shift with an arrow is not a selection key.
    app.tree_key(KeyEvent::new(KeyCode::Up, KeyModifiers::SHIFT));
    assert_eq!(app.tree_cache.as_ref().unwrap().cursor, 3);
}

#[test]
fn tree_opens_on_the_viewport_preview_heading() {
    let mut app = app();
    let second = app
        .outline
        .iter()
        .find(|item| item.path == "Second")
        .unwrap()
        .offset;
    let line = app
        .facts
        .source_line_offsets
        .partition_point(|start| *start <= second);
    app.viewport_preview = app.prepare_viewport_preview(false, &Default::default(), Some(line));
    assert!(app.viewport_preview.is_some());
    // The main cursor still sits on the first heading.
    app.set_point_row(0);
    app.enter_tree();
    let tree = app.tree_cache.as_ref().unwrap();
    assert_eq!(tree.offsets[tree.cursor], second);
}

#[test]
fn preview_rows_carry_the_link_pulse() {
    let mut app = app();
    app.viewport_preview = app.prepare_viewport_preview(false, &Default::default(), Some(4));
    let preview = app.viewport_preview.as_ref().unwrap();
    let screen_row = preview
        .source_lines
        .iter()
        .position(|line| *line == Some(4))
        .unwrap() as isize
        - preview.top;
    // The main view's row at that screen position shows another line.
    app.top = 0;
    app.set_point_row(0);
    app.link_flash = Some(crate::tui::LinkPulse::new(4, String::new()));
    app.hovered_link = Some((app.top + screen_row as usize, 0, 4));
    let mut frame = Canvas::new(app.width, app.height);
    app.draw(&mut frame).unwrap();
    let row = frame.row_ansi(HEADER_ROWS + screen_row as usize);
    assert!(ov_text::strip_ansi(&row).contains("A berry."));
    // The pulse paints its background on the previewed line; the stale
    // hover does not.
    assert!(row.contains("\x1b[48;2;"), "{row:?}");
    assert!(!row.contains(crate::tui::faces::LINK_HOVER.ansi));
}
