//! Startup visibility, fold depth, children and narrowed levels.

use super::support::{FOUR_LEVELS_ORG, alt, outline_offset, plain_rows};
use crate::folds::Folds;
use crate::tui::keymap::Command as ViewCommand;
use crate::tui::{App, FoldLanding};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::path::Path;

const CHILD_FOLD_ORG: &str = "Preamble\n* Alpha\nalpha body\n** Alpha one\none body\n*** Deep\ndeep body\n** Alpha two\ntwo body\n* Beta\nbeta body\n* Gamma\ngamma body\n";

#[test]
fn org_files_start_folded_as_their_startup_and_visibility_say() {
    let body = "* Alpha\nalpha body\n** Alpha one\none body\n* Beta\n\
                    :PROPERTIES:\n:VISIBILITY: folded\n:END:\nbeta body\n";
    let shown =
        |source: &str| plain_rows(&App::new(source, Path::new("start.org"), 80, 24)).join("\n");
    // The property alone folds one heading.
    let text = shown(body);
    assert!(
        text.contains("one body") && !text.contains("beta body"),
        "{text}"
    );
    // `#+STARTUP: overview` folds every heading; showall opens them.
    let text = shown(&format!("#+STARTUP: overview\n{body}"));
    for hidden in ["alpha body", "one body", "beta body"] {
        assert!(!text.contains(hidden), "{hidden} shown:\n{text}");
    }
    let text = shown(&format!(
        "#+STARTUP: showall\n{}",
        body.replace(":VISIBILITY: folded", ":VISIBILITY: all")
    ));
    assert!(
        text.contains("beta body") && text.contains("one body"),
        "{text}"
    );
    // Markdown has no such keywords, so a look-alike line changes nothing.
    let markdown = App::new(
        "#+STARTUP: overview\n# A\nbody\n",
        Path::new("a.md"),
        80,
        24,
    );
    assert!(markdown.folded.is_empty());
}

const LEVELS_ORG: &str = "* One\none body\n** Two\ntwo body\n:PROPERTIES:\n:X: y\n:END:\n\
                              *** Three\nthree body\n* Other\nother body\n";

#[test]
fn content_and_level_startup_show_headings_without_bodies() {
    let shown = |keyword: &str| {
        let app = App::new(
            &format!("#+STARTUP: {keyword}\n{LEVELS_ORG}"),
            Path::new("levels.org"),
            80,
            24,
        );
        (plain_rows(&app).join("\n"), app.show_drawers)
    };
    let (text, _) = shown("content");
    for heading in ["One …", "Two …", "Three …", "Other …"] {
        assert!(text.contains(heading), "{heading} missing:\n{text}");
    }
    assert!(!text.contains("body"), "{text}");
    let (text, _) = shown("show2levels");
    assert!(text.contains("One …") && text.contains("Two ⤷"), "{text}");
    assert!(!text.contains("Three") && !text.contains("body"), "{text}");
    let (text, _) = shown("show3levels");
    assert!(text.contains("Two …") && text.contains("Three ⤷"), "{text}");
    assert!(!text.contains("body"), "{text}");
    // showeverything opens drawers as `d` does; showall leaves them.
    let (text, drawers) = shown("showeverything");
    assert!(drawers && text.contains(":X: y") && text.contains("three body"));
    let (text, drawers) = shown("showall");
    assert!(!drawers && !text.contains(":X: y") && text.contains("three body"));
}

#[test]
fn visibility_content_hides_bodies_below_one_heading() {
    let source = "* Top\n:PROPERTIES:\n:VISIBILITY: content\n:END:\ntop body\n\
                      ** Kid\nkid body\n* Other\nother body\n";
    let app = App::new(source, Path::new("content.org"), 80, 24);
    let text = plain_rows(&app).join("\n");
    assert!(text.contains("Top …") && text.contains("Kid …"), "{text}");
    assert!(!text.contains("top body") && !text.contains("kid body"));
    assert!(text.contains("other body"), "{text}");
}

#[test]
fn ret_opens_a_hidden_body_and_then_folds_the_subtree() {
    let mut app = App::new(
        &format!("#+STARTUP: content\n{LEVELS_ORG}"),
        Path::new("levels.org"),
        80,
        24,
    );
    let one = outline_offset(&app, "One");
    app.select_heading(one);
    app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    let text = plain_rows(&app).join("\n");
    // The body shows; the children keep their hidden bodies.
    assert!(
        text.contains("one body") && text.contains("Two …"),
        "{text}"
    );
    assert_eq!(app.folded.get(one), None);
    app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(app.folded.get(one), Some(crate::folds::Fold::Subtree));
    assert!(!plain_rows(&app).join("\n").contains("Two"));
    // Left on a hidden body folds the subtree; Right opens it.
    let two = outline_offset(&app, "Two");
    app.key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    app.select_heading(two);
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
    assert_eq!(app.folded.get(two), Some(crate::folds::Fold::Subtree));
    app.key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    assert_eq!(app.folded.get(two), None);
}

/// Show the depth command's folds, as the window does for a small buffer.
fn fold_depth(app: &mut App, command: ViewCommand) {
    let folded = app.depth_folds(command).unwrap();
    app.apply_folds(folded, FoldLanding::Heading);
}

#[test]
fn fold_depth_shows_the_text_of_every_shown_level() {
    let mut app = App::new(FOUR_LEVELS_ORG, Path::new("levels.org"), 80, 24);
    let bodies = ["one body", "two body", "three body", "four body"];
    let headings = ["Two", "Three", "Four"];
    for shown in 1..=3 {
        fold_depth(&mut app, ViewCommand::FoldLevel(shown));
        let text = plain_rows(&app).join("\n");
        let shown = usize::from(shown);
        // Levels 1 to `shown` show with their text, nothing deeper.
        for (level, body) in bodies.iter().enumerate() {
            assert_eq!(
                text.contains(body),
                level < shown,
                "{body} at {shown}:\n{text}"
            );
        }
        for (level, heading) in headings.iter().enumerate() {
            assert_eq!(
                text.contains(heading),
                level + 1 < shown,
                "{heading}:\n{text}"
            );
        }
        assert!(text.contains("other body"), "{text}");
        let marked = ["One ↴", "Two ↴", "Three ↴"][shown - 1];
        assert!(text.contains(marked), "{marked} missing:\n{text}");
    }
}

#[test]
fn fold_depth_arrows_from_everything_open_step_one_level_with_text() {
    let mut app = App::new(FOUR_LEVELS_ORG, Path::new("levels.org"), 80, 24);
    let rows = |app: &App| plain_rows(app).join("\n");
    fold_depth(&mut app, ViewCommand::FoldLevel(0));
    // One less than everything is the deepest level less one, with the
    // text of every level still shown.
    fold_depth(&mut app, ViewCommand::FoldFewerLevels);
    let text = rows(&app);
    assert!(
        text.contains("Three ↴") && text.contains("three body") && text.contains("one body"),
        "{text}"
    );
    assert!(!text.contains("Four"), "{text}");
    fold_depth(&mut app, ViewCommand::FoldFewerLevels);
    let text = rows(&app);
    assert!(
        text.contains("Two ↴") && text.contains("two body"),
        "{text}"
    );
    assert!(!text.contains("Three"), "{text}");
    // Right steps back one level at a time; past the deepest level
    // everything shows.
    fold_depth(&mut app, ViewCommand::FoldMoreLevels);
    assert!(rows(&app).contains("Three ↴"), "{}", rows(&app));
    fold_depth(&mut app, ViewCommand::FoldMoreLevels);
    assert!(app.folded.is_empty(), "{:?}", app.folded);
    assert!(rows(&app).contains("four body"));
    fold_depth(&mut app, ViewCommand::FoldMoreLevels);
    assert!(app.folded.is_empty(), "{:?}", app.folded);
}

#[test]
fn fold_depth_commands_show_exactly_the_levels_asked_for() {
    let mut app = App::new(LEVELS_ORG, Path::new("levels.org"), 80, 24);
    let rows = |app: &App| plain_rows(app).join("\n");
    fold_depth(&mut app, ViewCommand::FoldLevel(1));
    let text = rows(&app);
    assert!(
        text.contains("One") && text.contains("Other") && !text.contains("Two"),
        "{text}"
    );
    // 0 shows everything: no fold is left, and every body shows.
    fold_depth(&mut app, ViewCommand::FoldLevel(2));
    assert!(!app.folded.is_empty());
    fold_depth(&mut app, ViewCommand::FoldLevel(0));
    assert!(app.folded.is_empty());
    let text = rows(&app);
    assert!(
        text.contains("one body") && text.contains("three body") && text.contains("other body"),
        "{text}"
    );
    fold_depth(&mut app, ViewCommand::FoldLevel(2));
    let text = rows(&app);
    assert!(
        text.contains("Two ↴") && text.contains("two body") && !text.contains("Three"),
        "{text}"
    );
    // The deepest level shows everything.
    fold_depth(&mut app, ViewCommand::FoldLevel(3));
    assert!(app.folded.is_empty(), "{:?}", app.folded);
}

#[test]
fn ret_opens_a_children_fold_with_its_children_folded() {
    let mut app = App::new(FOUR_LEVELS_ORG, Path::new("levels.org"), 80, 24);
    fold_depth(&mut app, ViewCommand::FoldLevel(2));
    let two = outline_offset(&app, "Two");
    app.select_heading(two);
    app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(app.folded.get(two), None);
    let text = plain_rows(&app).join("\n");
    assert!(
        text.contains("two body") && text.contains("Three ⤷") && !text.contains("three body"),
        "{text}"
    );
    app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(app.folded.get(two), Some(crate::folds::Fold::Subtree));
}

#[test]
fn line_search_opens_children_folds_above_the_match() {
    let mut app = App::new(FOUR_LEVELS_ORG, Path::new("levels.org"), 80, 24);
    fold_depth(&mut app, ViewCommand::FoldLevel(1));
    let one = outline_offset(&app, "One");
    app.start_search(1);
    for ch in "four body".chars() {
        app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    assert!(app.view.text.contains("four body"), "{}", app.view.text);
    assert_eq!(app.folded.get(one), None);
    app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert_eq!(app.folded.get(one), Some(crate::folds::Fold::Children));
    // A match in the entry's own text needs no change.
    app.start_search(1);
    for ch in "one body".chars() {
        app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    assert_eq!(app.folded.get(one), Some(crate::folds::Fold::Children));
}

#[test]
fn fold_depth_arrows_step_from_the_deepest_level_shown() {
    let mut app = App::new(LEVELS_ORG, Path::new("levels.org"), 80, 24);
    let (one, two, three) = (
        outline_offset(&app, "One"),
        outline_offset(&app, "Two"),
        outline_offset(&app, "Three"),
    );
    let depth = |app: &App| {
        app.folded
            .shown_depth(app.outline.iter().map(|item| (item.offset, item.level)))
    };
    // Nothing folded: every level shows, so one less is level 2.
    assert_eq!(depth(&app), 3);
    fold_depth(&mut app, ViewCommand::FoldFewerLevels);
    assert_eq!(depth(&app), 2);
    fold_depth(&mut app, ViewCommand::FoldFewerLevels);
    assert_eq!(depth(&app), 1);
    fold_depth(&mut app, ViewCommand::FoldFewerLevels);
    assert_eq!(depth(&app), 1);
    fold_depth(&mut app, ViewCommand::FoldMoreLevels);
    assert_eq!(depth(&app), 2);
    fold_depth(&mut app, ViewCommand::FoldMoreLevels);
    assert_eq!(depth(&app), 3);
    // The deepest heading is level 3: showing it opens everything, as
    // does a digit deeper than it, and then one more changes nothing.
    assert!(app.folded.is_empty(), "{:?}", app.folded);
    fold_depth(&mut app, ViewCommand::FoldMoreLevels);
    assert!(app.folded.is_empty(), "{:?}", app.folded);
    fold_depth(&mut app, ViewCommand::FoldLevel(1));
    fold_depth(&mut app, ViewCommand::FoldLevel(4));
    assert!(app.folded.is_empty(), "{:?}", app.folded);
    fold_depth(&mut app, ViewCommand::FoldLevel(2));
    assert_eq!(app.folded.get(two), Some(crate::folds::Fold::Children));
    assert_eq!(app.folded.get(three), Some(crate::folds::Fold::Subtree));
    assert_eq!(app.folded.get(one), None);
    // Mixed folds: a subtree folded by hand hides what is below it.
    fold_depth(&mut app, ViewCommand::FoldLevel(3));
    app.folded.set(two, Some(crate::folds::Fold::Subtree));
    assert_eq!(depth(&app), 2);
    fold_depth(&mut app, ViewCommand::FoldMoreLevels);
    assert!(app.folded.is_empty(), "{:?}", app.folded);
}

#[test]
fn fold_depth_puts_point_on_the_nearest_heading_still_shown() {
    let mut app = App::new(LEVELS_ORG, Path::new("levels.org"), 80, 24);
    let three = outline_offset(&app, "Three");
    app.select_heading(three);
    fold_depth(&mut app, ViewCommand::FoldLevel(1));
    let one = outline_offset(&app, "One");
    assert_eq!(app.heading_at_cursor().unwrap().offset, one);
}

#[test]
fn fold_depth_in_a_narrowed_subtree_counts_from_its_top_heading() {
    let mut app = App::new(LEVELS_ORG, Path::new("levels.org"), 80, 24);
    let (one, two, other) = (
        outline_offset(&app, "One"),
        outline_offset(&app, "Two"),
        outline_offset(&app, "Other"),
    );
    app.select_heading(two);
    app.zoom_content().unwrap();
    fold_depth(&mut app, ViewCommand::FoldLevel(1));
    assert_eq!(app.folded.get(two), Some(crate::folds::Fold::Children));
    // Headings outside the narrowing keep their folds.
    assert_eq!(app.folded.get(one), None);
    assert_eq!(app.folded.get(other), None);
}

#[test]
fn depth_fold_landing_stays_inside_the_narrowing_after_drawer_reflow() {
    let (_, source) = crate::test_fixtures::fixture!("docs/guide/navigation.md");
    let source = std::str::from_utf8(source).unwrap();
    // Large live Markdown guide (> STAGED_FOLD_BYTES): find its first section
    // instead of fixing line numbers.
    let section = source
        .lines()
        .position(|line| line == "## Displaying file contents")
        .unwrap()
        + 1;
    for width in [100, 54] {
        let mut app = App::new(source, Path::new("docs/guide/navigation.md"), width, 30);
        app.apply_initial_target(&crate::navigation_target::InitialTarget::Jump(
            crate::navigation_target::JumpTarget::Line(section + 4),
        ))
        .unwrap();
        app.zoom_content().unwrap();
        app.show_tail();
        for code in [KeyCode::Char('d'), KeyCode::Up] {
            app.key(KeyEvent::new(code, KeyModifiers::NONE));
        }
        // A projection can leave its row cache at the exclusive end;
        // folding must resolve a landing inside the current narrowing.
        app.cursor = app.content_range().1;
        let root = app.narrowed_to.unwrap();
        let folded = app.depth_folds(ViewCommand::FoldLevel(1)).unwrap();
        let landing = app.landing_heading(&folded).unwrap();
        assert!(
            app.outline_item_in_narrowing(landing),
            "width {width}: landing {} outside {:?}",
            app.outline[landing].offset,
            app.narrowed_source_range()
        );
        let (show, staged, anchor) = app
            .staged_fold_change(folded.clone(), FoldLanding::Heading)
            .unwrap();
        assert_eq!(anchor, Some(section));
        // A preview may decline an anchor above the viewport; put its
        // top at the narrowing root to exercise the accepted preview.
        app.top = app.content_range().0;
        let preview = app.prepare_viewport_preview(show, &staged, anchor).unwrap();
        let text = preview
            .lines
            .iter()
            .map(|row| pere_text::strip_ansi(row))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!text.contains("● Org and Markdown rendering"), "{text}");
        app.apply_folds(folded, FoldLanding::Heading);
        assert_eq!(app.narrowed_to, Some(root));
        let (start, end) = app.content_range();
        assert!((start..end).contains(&app.cursor), "width {width}");
        let text = plain_rows(&app)[start..end].join("\n");
        assert!(text.contains("Displaying file contents"), "{text}");
        assert!(!text.contains("● Org and Markdown rendering"), "{text}");
    }
}

#[test]
fn fold_depth_without_an_outline_says_so() {
    let app = App::new("just text\n", Path::new("plain.org"), 80, 24);
    assert!(app.depth_folds(ViewCommand::FoldLevel(2)).is_err());
}

#[test]
fn adopting_an_already_narrowed_projection_keeps_its_row_bounds() {
    for width in [100, 54] {
        let source = "* Before\nbefore body\n* Target\ntarget body\n* After\nafter body\n";
        let path = Path::new("narrowed.org");
        let mut app = App::new(source, path, width, 30);
        app.select_heading(outline_offset(&app, "Target"));
        app.zoom_content().unwrap();
        let bounds = app.content_range();
        let mut next = App::new(source, path, width, 30);
        next.select_heading(outline_offset(&next, "Target"));
        next.zoom_content().unwrap();
        app.adopt_stage(next);
        assert_eq!(app.content_range(), bounds);
        app.show_tail();
        fold_depth(&mut app, ViewCommand::FoldLevel(1));
        let (start, end) = app.content_range();
        assert!((start..end).contains(&app.cursor));
        let text = plain_rows(&app)[start..end].join("\n");
        assert!(text.contains("Target"), "{text}");
        assert!(
            !text.contains("Before") && !text.contains("After"),
            "{text}"
        );
    }
}

#[test]
fn line_search_opens_only_the_hidden_body_holding_the_match() {
    let mut app = App::new(
        &format!("#+STARTUP: content\n{LEVELS_ORG}"),
        Path::new("levels.org"),
        80,
        24,
    );
    let (one, two, three) = (
        outline_offset(&app, "One"),
        outline_offset(&app, "Two"),
        outline_offset(&app, "Three"),
    );
    app.start_search(1);
    for ch in "three body".chars() {
        app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    assert!(app.view.text.contains("three body"));
    assert_eq!(app.folded.get(three), None);
    // Its ancestors' bodies stay hidden: they do not hold the match.
    assert_eq!(app.folded.get(one), Some(crate::folds::Fold::Body));
    assert_eq!(app.folded.get(two), Some(crate::folds::Fold::Body));
    app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert_eq!(app.folded.get(three), Some(crate::folds::Fold::Body));
}

#[test]
fn named_fold_children_folds_every_depth_and_unfolds_them() {
    let mut app = App::new(CHILD_FOLD_ORG, Path::new("children.org"), 80, 24);
    let alpha = outline_offset(&app, "Alpha");
    let [one, deep, two] = ["Alpha one", "Deep", "Alpha two"].map(|t| outline_offset(&app, t));
    app.select_heading(alpha);
    assert!(app.named_input_command(ViewCommand::FoldChildren));
    assert_eq!(app.folded, Folds::from([one, deep, two]));
    let text = plain_rows(&app).join("\n");
    for shown in ["alpha body", "Alpha one", "Alpha two", "beta body"] {
        assert!(text.contains(shown), "{shown} hidden:\n{text}");
    }
    for hidden in ["one body", "Deep", "two body"] {
        assert!(!text.contains(hidden), "{hidden} shown:\n{text}");
    }
    assert_eq!(app.heading_at_cursor().unwrap().offset, alpha);

    // Unfolding reaches every depth, and opens the heading itself.
    app.folded = Folds::from([alpha, deep]);
    app.reflow(app.width, app.height);
    app.select_heading(alpha);
    assert!(app.named_input_command(ViewCommand::UnfoldChildren));
    assert!(app.folded.is_empty());
    assert!(plain_rows(&app).join("\n").contains("deep body"));

    // A nested heading with no children leaves the folds alone.
    app.select_heading(two);
    assert!(app.named_input_command(ViewCommand::FoldChildren));
    assert!(app.folded.is_empty());
    assert_eq!(app.echo_message.as_deref(), Some("No child headings"));

    // Plain arrows keep folding only the heading at point.
    app.select_heading(alpha);
    app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
    assert_eq!(app.folded, Folds::from([alpha]));
    app.key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    assert!(app.folded.is_empty());
}

#[test]
fn named_fold_children_on_a_childless_top_heading_or_preamble_apply_globally() {
    let mut app = App::new(CHILD_FOLD_ORG, Path::new("children.org"), 80, 24);
    let every: Folds = app.outline.iter().map(|item| item.offset).collect();
    let gamma = outline_offset(&app, "Gamma");
    app.select_heading(gamma);
    assert!(app.named_input_command(ViewCommand::FoldChildren));
    assert_eq!(app.folded, every);
    let rows: Vec<_> = plain_rows(&app)
        .into_iter()
        .filter(|row| !row.trim().is_empty())
        .collect();
    assert_eq!(rows.len(), 4, "{rows:?}");
    assert!(rows[0].contains("Preamble"));
    assert_eq!(app.heading_at_cursor().unwrap().offset, gamma);

    // Above the first heading, unfolding opens every heading.
    app.set_point_row(0);
    assert!(app.named_input_command(ViewCommand::UnfoldChildren));
    assert!(app.folded.is_empty());
    assert_eq!(app.cursor, 0);
    assert!(plain_rows(&app).join("\n").contains("deep body"));
    assert!(app.named_input_command(ViewCommand::FoldChildren));
    assert_eq!(app.folded, every);
}

#[test]
fn child_folds_before_entries_are_shared_by_org_and_markdown() {
    for width in [100, 54] {
        for (path, source) in [
            (
                "outside.org",
                "Preamble\n\n* First\nfirst body\n** Nested\nnested body\n* Last\nlast body\n",
            ),
            (
                "outside.md",
                "Preamble\n\n# First\nfirst body\n## Nested\nnested body\n# Last\nlast body\n",
            ),
        ] {
            let mut app = App::new(source, Path::new(path), width, 30);
            app.set_point_row(0);
            let every: Folds = app.outline.iter().map(|item| item.offset).collect();
            assert!(app.named_input_command(ViewCommand::FoldChildren));
            assert_eq!(app.folded, every);
            assert!(!plain_rows(&app).join("\n").contains("nested body"));
            assert!(app.named_input_command(ViewCommand::UnfoldChildren));
            assert!(app.folded.is_empty());
            assert!(plain_rows(&app).join("\n").contains("nested body"));
        }
    }
}

#[test]
fn named_fold_children_stays_inside_a_document_narrowing() {
    let source = "* Before\nbefore body\n** Before child\nold body\n\
                    * Target\ntarget body\n** Child\nchild body\n*** Grandchild\ngrand body\n\
                    * After\nafter body\n** After child\nlate body\n";
    let mut app = App::new(source, Path::new("narrowed-children.org"), 80, 24);
    let (before, before_child, target, child, grandchild, after, after_child) = (
        outline_offset(&app, "Before"),
        outline_offset(&app, "Before child"),
        outline_offset(&app, "Target"),
        outline_offset(&app, "Child"),
        outline_offset(&app, "Grandchild"),
        outline_offset(&app, "After"),
        outline_offset(&app, "After child"),
    );
    app.folded.set(before, Some(crate::folds::Fold::Subtree));
    app.folded.set(after, Some(crate::folds::Fold::Subtree));
    app.select_heading(target);
    app.zoom_content().unwrap();
    let narrowed_to = app.narrowed_to;
    let source_bounds = app.narrowed_source_range();

    assert!(app.named_input_command(ViewCommand::FoldChildren));
    assert_eq!(app.folded.get(target), None);
    assert_eq!(app.folded.get(child), Some(crate::folds::Fold::Subtree));
    assert_eq!(
        app.folded.get(grandchild),
        Some(crate::folds::Fold::Subtree)
    );
    assert_eq!(app.folded.get(before), Some(crate::folds::Fold::Subtree));
    assert_eq!(app.folded.get(before_child), None);
    assert_eq!(app.folded.get(after), Some(crate::folds::Fold::Subtree));
    assert_eq!(app.folded.get(after_child), None);
    assert_eq!(app.narrowed_to, narrowed_to);
    assert_eq!(app.narrowed_source_range(), source_bounds);
    let (start, end) = app.content_range();
    let text = plain_rows(&app)[start..end].join("\n");
    assert!(
        !text.contains("Before") && !text.contains("After"),
        "{text}"
    );

    assert!(app.named_input_command(ViewCommand::UnfoldChildren));
    assert_eq!(app.folded.get(child), None);
    assert_eq!(app.folded.get(grandchild), None);
    assert_eq!(app.folded.get(before), Some(crate::folds::Fold::Subtree));
    assert_eq!(app.folded.get(after), Some(crate::folds::Fold::Subtree));
    assert_eq!(app.narrowed_to, narrowed_to);
    assert_eq!(app.narrowed_source_range(), source_bounds);
    let (start, end) = app.content_range();
    let text = plain_rows(&app)[start..end].join("\n");
    assert!(
        !text.contains("Before") && !text.contains("After"),
        "{text}"
    );
}

#[test]
fn narrowed_childless_top_heading_fallback_changes_only_its_subtree() {
    let source = "* Before\nbefore body\n** Before child\nold body\n\
                    * Target\ntarget body\n* After\nafter body\n** After child\nlate body\n";
    let mut app = App::new(source, Path::new("narrowed-leaf.org"), 80, 24);
    let (before, target, after) = (
        outline_offset(&app, "Before"),
        outline_offset(&app, "Target"),
        outline_offset(&app, "After"),
    );
    app.folded.set(before, Some(crate::folds::Fold::Subtree));
    app.folded.set(after, Some(crate::folds::Fold::Subtree));
    app.select_heading(target);
    app.zoom_content().unwrap();
    let narrowed_to = app.narrowed_to;
    let source_bounds = app.narrowed_source_range();

    assert!(app.named_input_command(ViewCommand::FoldChildren));
    assert_eq!(app.folded.get(target), Some(crate::folds::Fold::Subtree));
    assert_eq!(app.folded.get(before), Some(crate::folds::Fold::Subtree));
    assert_eq!(app.folded.get(after), Some(crate::folds::Fold::Subtree));
    assert_eq!(app.narrowed_to, narrowed_to);
    assert_eq!(app.narrowed_source_range(), source_bounds);
    assert!(app.named_input_command(ViewCommand::UnfoldChildren));
    assert_eq!(app.folded.get(target), None);
    assert_eq!(app.folded.get(before), Some(crate::folds::Fold::Subtree));
    assert_eq!(app.folded.get(after), Some(crate::folds::Fold::Subtree));
    assert_eq!(app.narrowed_to, narrowed_to);
    assert_eq!(app.narrowed_source_range(), source_bounds);
}

#[test]
fn markdown_alt_arrows_fold_children() {
    let raw =
        "# Parent\nintro\n## Child\nchild body\n### Grandchild\ngrand body\n# Other\nother body\n";
    let mut app = App::new(raw, Path::new("children.md"), 80, 24);
    let parent = outline_offset(&app, "Parent");
    app.select_heading(parent);
    alt(&mut app, KeyCode::Right);
    let text = plain_rows(&app).join("\n");
    assert!(text.contains("Child") && text.contains("intro"));
    assert!(!text.contains("child body") && !text.contains("Grandchild"));
    assert!(text.contains("other body"));
    alt(&mut app, KeyCode::Left);
    assert!(plain_rows(&app).join("\n").contains("grand body"));
    assert!(app.folded.is_empty());
}

#[test]
fn large_file_named_fold_children_uses_the_staged_fold_path() {
    let mut source = String::from("* Big\n** Inner\n");
    for line in 0..400 {
        source.push_str(&format!("Body line {line} {}\n", "x".repeat(200)));
    }
    source.push_str("** Second\nTail\n");
    assert!(source.len() > 64 * 1024);
    let mut app = App::new(&source, Path::new("big.org"), 80, 24);
    let [inner, second] = ["Inner", "Second"].map(|t| outline_offset(&app, t));
    let (show_drawers, folded, anchor) = app.viewport_command(ViewCommand::FoldChildren).unwrap();
    assert_eq!(show_drawers, app.show_drawers);
    assert_eq!(folded, Folds::from([inner, second]));
    assert_eq!(anchor, Some(1));
    app.folded = folded;
    assert!(app.viewport_command(ViewCommand::FoldChildren).is_none());
    let (_, folded, _) = app.viewport_command(ViewCommand::UnfoldChildren).unwrap();
    assert!(folded.is_empty());
}
