//! Theme and heading-display invalidation across retained views.

use crate::tui::keymap::Command as ViewCommand;
use crate::tui::App;
use std::path::Path;

#[test]
fn a_theme_swap_restyles_the_shown_and_hidden_documents_on_the_next_frame() {
    use crate::tui::faces::{self, FaceAttributes, Theme};
    use crate::tui::{fit_active_view, ScreenSize};
    let screen = ScreenSize {
        width: 80,
        height: 24,
    };
    let default_heading = faces::ORG_LEVEL_1.ansi;
    let mut shown = App::new("* One\nBody\n", Path::new("shown.org"), 80, 24);
    let mut hidden = App::new("* Two\n", Path::new("hidden.org"), 80, 24);
    let mut stage_rx = None;
    assert!(!fit_active_view(screen, &mut shown, None, &mut stage_rx));
    assert!(shown.rows()[0].contains(default_heading));
    let rows_before = shown.view.text.clone();

    let alternative = Theme {
        name: "alternative".to_owned(),
        faces: vec![(
            faces::ORG_LEVEL_1,
            FaceAttributes {
                fg: Some(Some([1, 2, 3])),
                ..FaceAttributes::default()
            },
        )],
        ..Theme::default()
    };
    let generation = faces::activate(&[&alternative]);
    assert_ne!(shown.theme_generation, generation);
    // The next frame renders the shown view again: the cached rows
    // were styled with the old generation.
    assert!(fit_active_view(screen, &mut shown, None, &mut stage_rx));
    assert!(stage_rx.is_none(), "a same-size restyle renders in place");
    assert_eq!(shown.theme_generation, generation);
    assert_ne!(shown.view.text, rows_before);
    // The swapped face still colours the heading, in the new colour.
    let swapped = faces::ORG_LEVEL_1.ansi;
    assert_ne!(swapped, default_heading);
    assert!(swapped.contains("38;2;1;2;3"), "{swapped:?}");
    assert!(shown.rows()[0].contains(swapped), "{:?}", shown.rows()[0]);
    assert!(!shown.rows()[0].contains(default_heading));
    assert_eq!(
        crate::text::strip_ansi(&shown.rows()[0]),
        crate::render::with_bullets("{1} One")
    );
    // An unchanged theme costs the frame nothing more.
    assert!(!fit_active_view(screen, &mut shown, None, &mut stage_rx));
    // A buried buffer restyles when it is fitted to a window again.
    crate::tui::buffer::Fit::fit(&mut hidden, 80, 24);
    assert!(hidden.rows()[0].contains(swapped));

    // Back to the default theme: its own generation, its own colours.
    assert_eq!(faces::activate(&[]), 0);
    assert!(fit_active_view(screen, &mut shown, None, &mut stage_rx));
    assert_eq!(shown.view.text, rows_before);
}

#[test]
fn companion_keyword_markers_follow_contents_and_uncached_search_labels() {
    use crate::tui::{
        fit_active_view, run_heading_display_command, Canvas, DocumentTreeLabels, ScreenSize,
        TreeEntries,
    };
    for width in [100, 54] {
        let source = (0..60)
            .map(|i| format!("* TODO Item {i}\nbody\n"))
            .collect::<String>();
        let app = App::new(&source, Path::new("markers.org"), width, 30);
        let mut nav = crate::tui::navigation::Navigation::new(
            app,
            None,
            false,
            Path::new("markers.org").to_owned(),
        );
        nav.app.enter_tree();
        let screen = ScreenSize { width, height: 30 };
        let mut stage = None;
        let mut frame = Canvas::new(width, 30);
        for prefix in ["☐ TODO", "☐", "TODO"] {
            run_heading_display_command(&mut nav, ViewCommand::OrgCycleKeywordMarkers);
            fit_active_view(screen, &mut nav.app, None, &mut stage);
            nav.app.draw(&mut frame).unwrap();
            let tree = nav.app.tree_cache.as_ref().unwrap();
            let text = crate::text::strip_ansi(&tree.lines[0]);
            assert!(text.contains(&format!("{prefix} Item 0")), "{text}");
            if prefix == "☐" {
                assert!(!text.contains("TODO"));
            }
            let entries = DocumentTreeLabels {
                tree,
                source: &nav.app.source,
                literals: nav.app.literals.view(0..nav.app.source.len()),
                todo: nav.app.buffer.prepared_document().todo_keywords(),
                outline: &nav.app.outline,
                width: nav
                    .app
                    .frame_layout()
                    .companion
                    .map_or(width, |rect| rect.body.width),
                show_ids: false,
                keyword_markers: nav.app.paragraph_layout.headings().keyword_markers,
            };
            assert!(entries
                .search_text(59)
                .contains(&format!("{prefix} Item 59")));
            assert!(
                tree.lines[59].is_empty(),
                "search leaves offscreen rows uncached"
            );
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                for _ in 0..10 {
                    nav.app.draw(&mut frame).unwrap();
                }
            });
            assert_eq!(allocations, 0, "warm marker display allocated");
        }
    }
}

#[test]
fn companion_markers_preserve_file_defined_keyword_states() {
    use crate::tui::{fit_active_view, run_heading_display_command, ScreenSize};
    let source = "#+TODO: NEXT(n) | FIXED(f)\n* NEXT Pending\n* FIXED Finished\n";
    let path = Path::new("custom.org");
    let app = App::new(source, path, 100, 30);
    let mut nav = crate::tui::navigation::Navigation::new(app, None, false, path.to_owned());
    nav.app.enter_tree();
    let mut stage = None;
    let mut frame = crate::tui::Canvas::new(100, 30);
    for (pending, finished) in [
        ("☐ NEXT Pending", "☑ FIXED Finished"),
        ("☐ Pending", "☑ Finished"),
        ("NEXT Pending", "FIXED Finished"),
    ] {
        run_heading_display_command(&mut nav, ViewCommand::OrgCycleKeywordMarkers);
        fit_active_view(
            ScreenSize {
                width: 100,
                height: 30,
            },
            &mut nav.app,
            None,
            &mut stage,
        );
        nav.app.draw(&mut frame).unwrap();
        let tree = nav.app.tree_cache.as_ref().unwrap();
        assert!(crate::text::strip_ansi(&tree.lines[1]).contains(pending));
        assert!(crate::text::strip_ansi(&tree.lines[2]).contains(finished));
    }
}

#[test]
fn heading_display_commands_restyle_the_shown_and_hidden_documents() {
    use crate::tui::{fit_active_view, run_heading_display_command, ScreenSize};
    let screen = ScreenSize {
        width: 80,
        height: 24,
    };
    let path = Path::new("shown.org");
    let shown = App::new("* TODO One\nBody\n", path, 80, 24);
    let mut hidden = App::new("** DONE Two\n", Path::new("hidden.org"), 80, 24);
    let mut nav = crate::tui::navigation::Navigation::new(shown, None, false, path.to_owned());
    let mut stage_rx = None;
    assert!(!fit_active_view(screen, &mut nav.app, None, &mut stage_rx));
    assert_eq!(
        crate::text::strip_ansi(&nav.app.rows()[0]),
        crate::render::with_bullets("{1} TODO One")
    );

    run_heading_display_command(&mut nav, ViewCommand::OrgToggleLevelNumbers);
    assert_eq!(nav.app.echo_message.as_deref(), Some("Level numbers on"));
    // The next frame renders the shown view again, in place.
    assert!(fit_active_view(screen, &mut nav.app, None, &mut stage_rx));
    assert!(stage_rx.is_none(), "a same-size restyle renders in place");
    assert_eq!(
        crate::text::strip_ansi(&nav.app.rows()[0]),
        crate::render::with_bullets("{1}₁ TODO One")
    );
    assert!(!fit_active_view(screen, &mut nav.app, None, &mut stage_rx));

    for (shown, echo) in [
        ("{1}₁ ☐ TODO One", "Keyword markers: beside the keyword"),
        ("{1}₁ ☐ One", "Keyword markers: instead of the keyword"),
        ("{1}₁ TODO One", "Keyword markers: off"),
    ] {
        run_heading_display_command(&mut nav, ViewCommand::OrgCycleKeywordMarkers);
        assert_eq!(nav.app.echo_message.as_deref(), Some(echo));
        assert!(fit_active_view(screen, &mut nav.app, None, &mut stage_rx));
        assert_eq!(
            crate::text::strip_ansi(&nav.app.rows()[0]),
            crate::render::with_bullets(shown)
        );
    }
    // A buried buffer restyles when it is fitted to a window again.
    assert_eq!(
        crate::text::strip_ansi(&hidden.rows()[0]),
        crate::render::with_bullets("*{2} DONE Two")
    );
    crate::tui::buffer::Fit::fit(&mut hidden, 80, 24);
    assert_eq!(
        crate::text::strip_ansi(&hidden.rows()[0]),
        crate::render::with_bullets("*{2}₂ DONE Two")
    );

    run_heading_display_command(&mut nav, ViewCommand::OrgToggleLevelNumbers);
    assert!(fit_active_view(screen, &mut nav.app, None, &mut stage_rx));
    assert_eq!(
        crate::text::strip_ansi(&nav.app.rows()[0]),
        crate::render::with_bullets("{1} TODO One")
    );
}

#[test]
fn tree_ids_are_hidden_until_toggled_and_the_search_matches_shown_text() {
    use crate::tui::{fit_active_view, run_heading_display_command, ScreenSize, TreeSearch};
    let screen = ScreenSize {
        width: 80,
        height: 24,
    };
    let source = "* Root\n:PROPERTIES:\n:ID: org:root\n:END:\n** Child\n:PROPERTIES:\n:ID: org:child\n:END:\n";
    let path = Path::new("ids.org");
    let mut app = App::new(source, path, 80, 24);
    app.enter_tree();
    let shown = |app: &App| -> Vec<String> {
        app.tree_cache
            .as_ref()
            .unwrap()
            .lines
            .iter()
            .map(|line| crate::text::strip_ansi(line))
            .collect()
    };
    assert!(shown(&app)[0].ends_with("Root"), "{:?}", shown(&app));
    assert!(shown(&app)[1].ends_with("Child"));
    let mut nav = crate::tui::navigation::Navigation::new(app, None, false, path.to_owned());
    let mut stage_rx = None;

    run_heading_display_command(&mut nav, ViewCommand::OutlineToggleIds);
    assert_eq!(nav.app.echo_message.as_deref(), Some("Tree IDs on"));
    assert!(fit_active_view(screen, &mut nav.app, None, &mut stage_rx));
    assert!(nav.app.tree_only(), "the tree stays open");
    let rows = shown(&nav.app);
    assert!(rows[0].ends_with("Root  [org:root]"), "{rows:?}");
    assert!(rows[1].ends_with("Child  [org:child]"), "{rows:?}");
    assert!(
        nav.app.tree_cache.as_ref().unwrap().lines[0].contains(crate::tui::faces::OUTLINE_ID.ansi),
        "IDs use the outline-id face"
    );

    run_heading_display_command(&mut nav, ViewCommand::OutlineToggleIds);
    assert_eq!(nav.app.echo_message.as_deref(), Some("Tree IDs off"));
    assert!(fit_active_view(screen, &mut nav.app, None, &mut stage_rx));
    assert!(shown(&nav.app).iter().all(|row| !row.contains("org:")));

    // The tree search matches the rows as drawn: hidden IDs are not
    // searched, shown ones are.
    let matches = |app: &mut App| {
        app.set_tree_search(Some(TreeSearch {
            input_cursor: 0,
            query: "org:child".to_owned(),
            matches: Vec::new(),
            selected: 0,
            origin_cursor: 0,
            origin_top: 0,
            direction: 1,
        }));
        app.refresh_tree_search();
        app.tree_search().unwrap().matches.clone()
    };
    assert!(matches(&mut nav.app).is_empty());
    run_heading_display_command(&mut nav, ViewCommand::OutlineToggleIds);
    assert!(fit_active_view(screen, &mut nav.app, None, &mut stage_rx));
    assert_eq!(matches(&mut nav.app), [1]);
}
