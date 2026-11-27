//! Named visibility admission and partial-zoom command routing.

use crate::document::OutlineDocument;
use crate::document::mode::ORG_MODE;
use crate::navigation_target::{InitialTarget, JumpTarget};
use crate::tui::keymap::Command;
use crate::tui::navigation::Navigation;
use crate::tui::{
    App, ScreenSize, run_visibility_command, spawn_view_update, widen_partial_zoom_command,
    zoom_source_section,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::path::Path;

#[test]
fn named_visibility_actions_stay_with_the_visibility_owner() {
    let path = Path::new("named-visibility.org");
    let document = OutlineDocument::from_source(
        &ORG_MODE,
        "* Parent\nBody\n** Child\nChild body\n* Next\nTail\n",
        path,
    );
    let screen = ScreenSize {
        width: 80,
        height: 24,
    };
    let owned = [
        Command::ToggleDrawers,
        Command::FoldChildren,
        Command::UnfoldChildren,
        Command::ToggleFold,
        Command::FoldEntry,
        Command::UnfoldEntry,
        Command::OrgCycle,
        Command::OrgShifttab,
        Command::FoldLevel(1),
        Command::FoldMoreLevels,
        Command::FoldFewerLevels,
        Command::NarrowToSubtreeToggle,
        Command::NarrowToSubtree,
        Command::Widen,
    ];
    for command in owned {
        assert!(command.changes_visibility(), "{command:?}");
        let app = App::from_document(&document, path, screen.width, screen.height);
        let mut nav = Navigation::new(app, None, false, path.to_owned());
        assert_eq!(
            run_visibility_command(&mut nav, &document, None, command, screen, None),
            None,
            "{command:?} must not fall through to raw window input"
        );
    }

    // Every visibility action waits behind the same pending document stage.
    // Keep the original input chord as provenance; its binding must never be
    // reinterpreted when the stage lands.
    let app = App::from_document(&document, path, screen.width, screen.height);
    let mut nav = Navigation::new(app, None, false, path.to_owned());
    nav.stage_rx = Some(spawn_view_update(&nav.app));
    let rebound = KeyEvent::new(KeyCode::Char('x'), KeyModifiers::ALT);
    for command in owned {
        assert_eq!(
            run_visibility_command(&mut nav, &document, None, command, screen, Some(rebound)),
            None
        );
        assert_eq!(
            nav.take_stage_wait().map(|(d, key)| (d.command, key)),
            Some((command, Some(rebound)))
        );
    }
}

#[test]
fn point_and_ordinary_mark_commands_keep_their_resolved_owner() {
    let path = Path::new("visibility-remainder.org");
    let document = OutlineDocument::from_source(&ORG_MODE, "* Parent\nBody\n", path);
    let screen = ScreenSize {
        width: 80,
        height: 24,
    };
    for command in [
        Command::ForwardChar,
        Command::BackwardChar,
        Command::ForwardWord,
        Command::BackwardWord,
        Command::BeginningOfLine,
        Command::EndOfLine,
        Command::PopMark,
    ] {
        assert!(command.changes_visibility(), "{command:?}");
        let app = App::from_document(&document, path, screen.width, screen.height);
        let mut nav = Navigation::new(app, None, false, path.to_owned());
        assert_eq!(
            run_visibility_command(&mut nav, &document, None, command, screen, None),
            Some(command),
            "{command:?} stays with its point/history owner"
        );
    }
}

#[test]
fn named_up_heading_widens_a_partial_zoom_only_at_its_root() {
    let path = Path::new("named-up.org");
    let raw = "* Top\nTop body\n** Child\nChild body\n* Other\nOther body\n";
    let document = OutlineDocument::from_source(&ORG_MODE, raw, path);
    let target = InitialTarget::Jump(JumpTarget::Heading("Child".to_owned()));
    let section = zoom_source_section(&document, &target).unwrap();
    let start =
        pere_text::checked_substr_range(&document, section, "section borrows from document").start;
    let mut app = App::from_document(
        &document.section(start..start + section.len()),
        path,
        80,
        24,
    );
    app.source_byte_base = start;
    let mut nav = Navigation::new(app, None, true, path.to_owned());

    nav.app.start_search(1);
    assert!(
        !widen_partial_zoom_command(
            &mut nav,
            &document,
            Some(&target),
            Command::UpHeading,
            80,
            24,
        )
        .unwrap()
    );
    assert!(nav.partial_zoom);
    nav.app.cancel_search();

    assert!(
        widen_partial_zoom_command(
            &mut nav,
            &document,
            Some(&target),
            Command::UpHeading,
            80,
            24,
        )
        .unwrap()
    );
    assert!(!nav.partial_zoom);
    assert_eq!(nav.app.source.len(), raw.len());
    assert_eq!(
        nav.app
            .heading_at_cursor()
            .map(|heading| heading.title.as_str()),
        Some("Top")
    );
}

#[test]
fn tree_named_toggle_folds_the_selected_child() {
    let path = Path::new("tree-toggle.org");
    let document = OutlineDocument::from_source(
        &ORG_MODE,
        "* Parent\nParent body\n** Child\nChild body\n* Other\nOther body\n",
        path,
    );
    let screen = ScreenSize {
        width: 80,
        height: 24,
    };
    let mut app = App::from_document(&document, path, screen.width, screen.height);
    let child = app.outline[1].offset;
    app.enter_tree();
    app.tree_cache.as_mut().unwrap().cursor = 1;
    crate::tui::window::synchronize_companion(&mut app);
    assert_eq!(
        app.heading_at_cursor().map(|heading| heading.offset),
        Some(child)
    );
    let mut nav = Navigation::new(app, None, false, path.to_owned());
    assert_eq!(
        run_visibility_command(&mut nav, &document, None, Command::ToggleFold, screen, None),
        None
    );
    assert!(nav.app.folded.contains(&child));
}

#[test]
fn named_heading_search_step_rebases_a_peer_fold_before_revealing_child() {
    let path = Path::new("peer-heading-search.org");
    let document = OutlineDocument::from_source(
        &ORG_MODE,
        "* Parent\nParent body\n** Child\nChild body\n* Other\nOther body\n",
        path,
    );
    let mut app = App::from_document(&document, path, 80, 24);
    let parent = app.outline[0].offset;
    let child = app.outline[1].offset;
    app.start_outline_search();
    let mut peer = app.attached_view(54, 24, None);
    peer.folded.insert(parent);
    peer.reflow(54, 24);
    assert!(peer.folded.contains(&parent));
    assert!(
        !app.folded.contains(&parent),
        "search view has an older fold snapshot"
    );

    assert!(app.search_input_command(Some(Command::MenuNext), None, None));
    assert_eq!(
        app.heading_at_cursor().map(|heading| heading.offset),
        Some(child)
    );
    peer.refresh_buffer_state();
    assert_eq!(
        app.folded, peer.folded,
        "search preview uses current shared folds"
    );
    assert!(
        !peer.folded.contains(&parent),
        "the child preview explicitly reveals its parent in shared state"
    );
}
