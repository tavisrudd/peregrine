//! Search rebasing, folds, stages and anchor preservation.

use super::support::{outline_offset, plain_rows};
use crate::folds::Folds;
use crate::navigation_target::{InitialTarget, JumpTarget};
use crate::tui::keymap::Command as ViewCommand;
use crate::tui::{App, FoldLanding, SearchMode, ViewportPreview, stage_ends};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::path::Path;

// A bounded preview needs a real render boundary within its backward window.
// Keep the source-line count stable while separating the last paragraph.
fn staged_filler() -> String {
    let line = "Some earlier content in this document.\n";
    format!(
        "{}* Nearby boundary\n{}",
        line.repeat(2180),
        line.repeat(19)
    )
}

#[test]
fn stage_adoption_rebases_the_search_origin() {
    use crate::target_selection::zoom_source_section;
    let raw = "* A\na text\n* B\n** B1\nb1 text\n** B2\nb2 text\n* C\n";
    let path = Path::new("s.org");
    let document =
        crate::document::OutlineDocument::from_source(&crate::document::mode::ORG_MODE, raw, path);
    let target = InitialTarget::Jump(JumpTarget::Heading("B".to_owned()));
    let section = zoom_source_section(&document, &target).unwrap();
    let start =
        pere_text::checked_substr_range(&document, section, "section borrows from document").start;
    let mut partial = App::from_document(
        &document.section(start..start + section.len()),
        path,
        80,
        24,
    );
    partial.source_byte_base = start;
    let b1 = partial
        .outline
        .iter()
        .find(|item| item.path.ends_with("B1"))
        .unwrap()
        .offset;
    partial.select_heading(b1);
    partial.set_fold(Some(true));
    partial.start_outline_search();
    let search = partial.search().unwrap();
    assert_eq!(partial.outline[search.origin_candidate].offset, b1);
    partial.adopt_stage(App::from_document(&document, path, 80, 24));
    let search = partial.search().unwrap();
    assert_eq!(partial.outline[search.origin_candidate].offset, b1 + start);
    assert_eq!(
        search.origin_folded.as_ref().unwrap(),
        &Folds::from([b1 + start])
    );
}

#[test]
fn a_later_stage_folds_only_the_headings_it_adds() {
    let head = "#+STARTUP: overview\n* One\nbody\n";
    let source = format!("{head}* Two\ntwo body\n");
    let mut app = App::new(head, Path::new("x.org"), 80, 24);
    let one = outline_offset(&app, "One");
    assert!(app.folded.contains(&one));
    app.set_fold(Some(false));
    app.adopt_stage(App::new(&source, Path::new("x.org"), 80, 24));
    let two = outline_offset(&app, "Two");
    assert_eq!(app.folded, Folds::from([two]));
}

#[test]
fn large_file_stages_end_on_complete_lines() {
    let source = "* Root\nλ body.\n".repeat(12_000);
    let ends = stage_ends(&source);
    assert!(ends.len() >= 3);
    assert_eq!(ends.last(), Some(&source.len()));
    for end in ends.iter().take(ends.len() - 1) {
        assert!(source.is_char_boundary(*end));
        assert_eq!(source.as_bytes()[end - 1], b'\n');
    }
}

#[test]
fn staged_view_keeps_heading_search_and_cancel_location() {
    let prefix = "* Root\nLine one.\nLine two.\n";
    let mut app = App::new(prefix, Path::new("x.org"), 80, 20);
    let original = app
        .view
        .source_lines
        .iter()
        .position(|line| *line == Some(3))
        .unwrap();
    app.set_point_row(original);
    app.top = original.saturating_sub(1);
    app.start_outline_search();
    let rendered = app.view.text.as_ptr();
    app.cancel_search();
    assert_eq!(app.view.text.as_ptr(), rendered);
    app.start_outline_search();
    let next = App::new(
        &format!("{prefix}* Later\nMore.\n"),
        Path::new("x.org"),
        80,
        20,
    );
    app.adopt_stage(next);
    assert_eq!(app.search().unwrap().mode, SearchMode::Headings);
    app.cancel_search();
    assert_eq!(app.view.source_lines[app.cursor], Some(3));
}

#[test]
fn large_file_staged_fold_level_lands_point_where_the_final_view_does() {
    let filler = staged_filler();
    let source = format!(
        "* Earlier\n{filler}* Parent\nParent body.\n** Child A\nA body.\n\
             ** Child B\nB body.\n* After\n{}",
        "After body.\n".repeat(60)
    );
    assert!(source.len() > 64 * 1024);
    let path = Path::new("x.org");
    let mut app = App::new(&source, path, 80, 22);
    let rows = plain_rows(&app);
    let row_of = |text: &str| rows.iter().position(|row| row.contains(text)).unwrap();
    // Point on a child heading that `f 1` hides; its parent is on
    // screen above it.
    app.set_point_row(row_of("Child B"));
    app.top = row_of("Parent") - 3;
    let folded = app.depth_folds(ViewCommand::FoldLevel(1)).unwrap();
    let (show_drawers, folded, anchor) = app
        .staged_fold_change(folded, FoldLanding::Heading)
        .unwrap();
    // Applied at once, point goes to the parent; the staged change
    // anchors there too.
    let mut direct = App::new(&source, path, 80, 22);
    direct.cursor = app.cursor;
    direct.top = app.top;
    direct.apply_folds(folded.clone(), FoldLanding::Heading);
    assert!(plain_rows(&direct)[direct.cursor].contains("Parent"));
    assert_eq!(anchor, direct.view.source_lines[direct.cursor]);
    let preview = app
        .prepare_viewport_preview(show_drawers, &folded, anchor)
        .unwrap();
    assert!(
        pere_text::strip_ansi(&preview.lines[preview.cursor]).contains("Parent"),
        "{:?}",
        pere_text::strip_ansi(&preview.lines[preview.cursor])
    );
    // The background render lands with point on the same heading, at
    // the same screen row as the preview.
    app.pending_view = Some((app.show_drawers, app.folded.clone()));
    let screen_offset = preview.screen_offset();
    app.viewport_preview = Some(preview);
    app.folded = folded.clone();
    app.adopt_stage(App::new_with_view(
        &source,
        &crate::document::mode::ORG_MODE,
        path,
        80,
        22,
        show_drawers,
        folded,
    ));
    assert!(plain_rows(&app)[app.cursor].contains("Parent"));
    assert_eq!(
        app.cursor - app.frame_layout().content_top(app.top),
        screen_offset
    );
}

#[test]
fn large_file_staged_change_keeps_the_narrowing() {
    let filler = staged_filler();
    let source = format!(
        "* Earlier\n{filler}* Target\n:PROPERTIES:\n:ID: inside-target\n:END:\nTarget body.\n\
             ** Child\nChild body.\n* After\nAfter body.\n"
    );
    assert!(source.len() > 64 * 1024);
    let mut app = App::new(&source, Path::new("x.org"), 80, 22);
    app.set_point_row(
        app.view
            .source_lines
            .iter()
            .position(|line| *line == Some(2202))
            .unwrap(),
    );
    app.top = app.cursor.saturating_sub(12);
    app.zoom_content().unwrap();
    assert_eq!(app.content_range().0, app.cursor);
    let outside = |preview: &ViewportPreview| {
        preview
            .lines
            .iter()
            .map(|line| pere_text::strip_ansi(line))
            .filter(|line| line.contains("After") || line.contains("earlier content"))
            .collect::<Vec<_>>()
    };
    // Drawers shown (`d`) and a fold level, each staged from the top of
    // the narrowing.
    let drawers = app
        .viewport_change(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE))
        .unwrap();
    let levels = app
        .staged_fold_change(
            app.depth_folds(ViewCommand::FoldLevel(1)).unwrap(),
            FoldLanding::Heading,
        )
        .unwrap();
    for (show_drawers, folded, anchor) in [drawers, levels] {
        let preview = app
            .prepare_viewport_preview(show_drawers, &folded, anchor)
            .unwrap();
        assert_eq!(outside(&preview), Vec::<String>::new());
        // Point stays on the narrowing's first row, at the top of the
        // window, as in the full view: no blank rows above it.
        assert_eq!(preview.top, 0);
        assert!(pere_text::strip_ansi(&preview.lines[0]).contains("Target"));
    }
    let preview = app
        .prepare_viewport_preview(true, &app.folded, None)
        .unwrap();
    assert!(
        preview
            .lines
            .iter()
            .any(|line| line.contains("inside-target"))
    );
    assert!(
        preview
            .lines
            .iter()
            .any(|line| line.contains("Child body."))
    );
}

#[test]
fn large_file_drawer_and_fold_refresh_keep_the_viewport_anchor() {
    let filler = staged_filler();
    let source = format!(
        "* Earlier\n{filler}* Target\n:PROPERTIES:\n:ID: visible-near-target\n:END:\nTarget body.\n* After\nAfter body.\n"
    );
    assert!(source.len() > 64 * 1024);
    let source = source.replace(
        "* After\nAfter body.\n",
        &format!("* After\n{}", "After body.\n\n".repeat(60)),
    );
    let path = Path::new("x.org");
    let mut app = App::new(&source, path, 80, 22);
    let target_line = 2202;
    app.set_point_row(
        app.view
            .source_lines
            .iter()
            .position(|line| *line == Some(target_line))
            .unwrap(),
    );
    app.top = app.cursor.saturating_sub(2);
    // Drawn rows: the header covers the first logical row here.
    let drawn = |app: &App| app.cursor - app.frame_layout().content_top(app.top);
    let screen_row = drawn(&app);

    let (show_drawers, folded, anchor) = app
        .viewport_change(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE))
        .unwrap();
    assert!(show_drawers);
    let preview = app
        .prepare_viewport_preview(show_drawers, &folded, anchor)
        .unwrap();
    assert!(
        preview
            .lines
            .iter()
            .any(|line| line.contains("visible-near-target"))
    );
    app.show_drawers = show_drawers;
    app.adopt_stage(App::new_with_view(
        &source,
        &crate::document::mode::ORG_MODE,
        path,
        80,
        22,
        show_drawers,
        folded,
    ));
    assert_eq!(app.view.source_lines[app.cursor], Some(target_line));
    // This case tests retained screen offset away from EOF; the separate
    // EOF regression checks the padded clamp and full viewport rows.
    assert_eq!(drawn(&app), screen_row);

    app.set_point_row(
        app.view
            .source_lines
            .iter()
            .position(|line| *line == Some(target_line + 4))
            .unwrap(),
    );
    let (show_drawers, folded, anchor) = app
        .viewport_change(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    let preview = app
        .prepare_viewport_preview(show_drawers, &folded, anchor)
        .unwrap();
    assert_eq!(preview.source_line(), Some(target_line));
    assert!(preview.lines.iter().any(|line| line.contains("Target ⤷")));
    assert!(
        !preview
            .lines
            .iter()
            .any(|line| line.contains("Target body."))
    );
    app.viewport_preview = Some(preview);
    app.folded = folded.clone();
    let folded_screen_row = app.viewport_preview.as_ref().unwrap().screen_offset();
    // A fold key given behind the preview waits for the stage
    // (`run_visibility_command`), then acts on the landed view.
    app.adopt_stage(App::new_with_view(
        &source,
        &crate::document::mode::ORG_MODE,
        path,
        80,
        22,
        show_drawers,
        folded,
    ));
    assert_eq!(app.view.source_lines[app.cursor], Some(target_line));
    assert_eq!(
        app.cursor - app.frame_layout().content_top(app.top),
        folded_screen_row
    );
    let (show_drawers, unfolded, anchor) = app
        .viewport_change(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE))
        .unwrap();
    let unfolded_preview = app
        .prepare_viewport_preview(show_drawers, &unfolded, anchor)
        .unwrap();
    assert!(
        unfolded_preview
            .lines
            .iter()
            .any(|line| line.contains("Target body."))
    );
    assert_eq!(unfolded_preview.screen_offset(), folded_screen_row);
    app.viewport_preview = Some(unfolded_preview);
    app.folded = unfolded.clone();
    app.adopt_stage(App::new_with_view(
        &source,
        &crate::document::mode::ORG_MODE,
        path,
        80,
        22,
        show_drawers,
        unfolded,
    ));
    let (_, refolded, anchor) = app
        .viewport_change(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE))
        .unwrap();
    app.viewport_preview = app.prepare_viewport_preview(show_drawers, &refolded, anchor);
    app.folded = refolded.clone();
    app.adopt_stage(App::new_with_view(
        &source,
        &crate::document::mode::ORG_MODE,
        path,
        80,
        22,
        show_drawers,
        refolded,
    ));
    assert_eq!(app.view.source_lines[app.cursor], Some(target_line));

    let (show_drawers, folded, anchor) = app
        .viewport_change(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE))
        .unwrap();
    app.viewport_preview = app.prepare_viewport_preview(show_drawers, &folded, anchor);
    app.preview_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    let selected_line = app
        .viewport_preview
        .as_ref()
        .unwrap()
        .source_line()
        .unwrap();
    let selected_screen_row = app.viewport_preview.as_ref().unwrap().screen_offset();
    app.show_drawers = show_drawers;
    app.adopt_stage(App::new_with_view(
        &source,
        &crate::document::mode::ORG_MODE,
        path,
        80,
        22,
        show_drawers,
        folded,
    ));
    assert_eq!(app.view.source_lines[app.cursor], Some(selected_line));
    assert_eq!(
        app.cursor - app.frame_layout().content_top(app.top),
        selected_screen_row
    );
}

#[test]
fn eof_preview_rows_match_the_final_clamped_viewport() {
    for width in [100, 54] {
        let filler: String = (0..2200)
            .map(|line| {
                if line % 32 == 0 {
                    format!("* Earlier {line}\n")
                } else {
                    format!("Earlier body {line} with enough padding to stage.\n")
                }
            })
            .collect();
        let source = format!(
            "{filler}* Target\n:PROPERTIES:\n:ID: target\n:END:\nTarget body.\n* After\nAfter body.\n"
        );
        let path = Path::new("eof-preview.org");
        let mut app = App::new(&source, path, width, 30);
        app.select_heading(outline_offset(&app, "Target"));
        assert!(
            plain_rows(&app)[app.cursor].contains("Target"),
            "point row: {}",
            plain_rows(&app)[app.cursor]
        );
        let preview = app
            .prepare_viewport_preview(true, &app.folded, None)
            .unwrap();
        let top = preview.top;
        let rows: Vec<_> = (0..app.viewport_height())
            .map(|row| {
                let index = top + row as isize;
                usize::try_from(index)
                    .ok()
                    .and_then(|i| preview.lines.get(i))
                    .map_or_default(|line| pere_text::strip_ansi(line))
            })
            .collect();
        let screen = preview.screen_offset();
        app.viewport_preview = Some(preview);
        app.show_drawers = true;
        app.adopt_stage(App::new_with_view(
            &source,
            &crate::document::mode::ORG_MODE,
            path,
            width,
            30,
            true,
            app.folded.clone(),
        ));
        let plain = plain_rows(&app);
        let body_top = app.frame_layout().content_top(app.top);
        let final_rows: Vec<_> = (body_top..body_top + app.viewport_height())
            .map(|i| plain.get(i).cloned().unwrap_or_default())
            .collect();
        assert_eq!(rows, final_rows, "width {width}");
        assert_eq!(screen, app.cursor - app.frame_layout().content_top(app.top));
    }
}

#[test]
fn preview_refuses_folded_item_context_outside_its_bounded_slice() {
    for width in [100, 54] {
        let source = format!(
            "* Root\n- Item\n{}- After item\nTail\n",
            "  Hidden continuation with enough padding to stage.\n".repeat(2200)
        );
        let mut app = App::new(&source, Path::new("partial-item.org"), width, 30);
        app.set_point_row(app.view.row_for_line(300).unwrap());
        app.top = app.cursor - 5;
        let mut folded = app.folded.clone();
        folded.insert(source.find("- Item").unwrap());
        // The item opener lies outside the bounded backward scan. Rendering
        // that slice would silently drop its fold and expose its hidden body.
        assert!(
            app.prepare_viewport_preview(false, &folded, Some(300))
                .is_none()
        );
        app.retain_stage_landing(300);
        app.folded = folded.clone();
        app.adopt_stage(App::new_with_view(
            &source,
            &crate::document::mode::ORG_MODE,
            Path::new("partial-item.org"),
            width,
            30,
            false,
            folded,
        ));
        assert!(!plain_rows(&app)[app.cursor].contains("Hidden continuation"));
        assert!(
            plain_rows(&app)
                .iter()
                .any(|row| row.contains("After item"))
        );
        assert!(
            !plain_rows(&app)
                .iter()
                .any(|row| row.contains("Hidden continuation"))
        );
    }
}
