//! Heading, block, drawer, list and global cycling.

use super::support::{FOUR_LEVELS_ORG, outline_offset, plain_rows};
use crate::folds::{Fold, Folds, GlobalCycle};
use crate::tui::keymap::Command as ViewCommand;
use crate::tui::{App, CycleAt, FoldLanding, run_org_cycle};
use std::path::Path;

/// `TAB` on point's row, as the window runs it for a small buffer:
/// the echo, or `"moved"` when point went to a heading.
fn org_cycle(app: &mut App) -> &'static str {
    match app.cycle_at_point() {
        CycleAt::Folds(folded, landing, state) => {
            app.apply_folds(folded, landing);
            state
        }
        CycleAt::Heading(offset) => {
            app.select_heading(offset);
            "moved"
        }
        CycleAt::Message(message) => message,
    }
}

fn point_to_text(app: &mut App, text: &str) {
    app.set_point_row(
        plain_rows(app)
            .iter()
            .position(|row| row.contains(text))
            .unwrap_or_else(|| panic!("{text} not shown:\n{}", plain_rows(app).join("\n"))),
    );
}

const CYCLE_ORG: &str = "* Top\ntop body\n** Child\nchild body\n*** Grand\ngrand body\n\
                             ** Empty child\n:PROPERTIES:\n:ID: e\n:END:\n* Leaf\nleaf body\n\
                             - item\n  - sub\n#+begin_src sh\necho block\n#+end_src\n\
                             :LOGBOOK:\n- logged\n:END:\n* Bare\n";

#[test]
fn org_cycle_rotates_a_heading_with_children() {
    let mut app = App::new(CYCLE_ORG, Path::new("cycle.org"), 80, 40);
    let rows = |app: &App| plain_rows(app).join("\n");
    point_to_text(&mut app, "Top");
    // Everything shows, so the first TAB folds.
    assert_eq!(org_cycle(&mut app), "FOLDED");
    let text = rows(&app);
    assert!(text.contains("Top ⤷"), "{text}");
    assert!(
        !text.contains("top body") && !text.contains("Child"),
        "{text}"
    );
    assert_eq!(org_cycle(&mut app), "CHILDREN");
    let text = rows(&app);
    assert!(text.contains("top body"), "{text}");
    assert!(text.contains("Child ⤷"), "{text}");
    // Its only text is a hidden drawer: nothing to fold, no mark.
    assert!(text.contains("Empty child") && !text.contains("Empty child ⤷"));
    assert!(
        !text.contains("child body") && !text.contains("Grand"),
        "{text}"
    );
    assert_eq!(org_cycle(&mut app), "SUBTREE");
    let text = rows(&app);
    for shown in ["top body", "child body", "Grand", "grand body"] {
        assert!(text.contains(shown), "{shown}:\n{text}");
    }
    assert!(!text.contains('⤷'), "{text}");
    assert_eq!(org_cycle(&mut app), "FOLDED");
    // Point stays on the heading throughout.
    assert!(plain_rows(&app)[app.cursor].contains("Top"));
}

#[test]
fn org_cycle_toggles_a_leaf_and_leaves_an_empty_heading() {
    let mut app = App::new(CYCLE_ORG, Path::new("cycle.org"), 80, 40);
    point_to_text(&mut app, "Leaf");
    assert_eq!(org_cycle(&mut app), "FOLDED");
    assert!(!plain_rows(&app).join("\n").contains("leaf body"));
    assert_eq!(org_cycle(&mut app), "SUBTREE");
    assert!(plain_rows(&app).join("\n").contains("leaf body"));
    point_to_text(&mut app, "Bare");
    let before = app.folded.clone();
    assert_eq!(org_cycle(&mut app), "EMPTY ENTRY");
    assert_eq!(app.folded, before);
}

#[test]
fn org_cycle_acts_on_the_element_at_point() {
    let mut app = App::new(CYCLE_ORG, Path::new("cycle.org"), 80, 40);
    let before = app.folded.clone();
    // Body text: point goes back to its heading, as in a read-only Org
    // buffer.
    point_to_text(&mut app, "child body");
    assert_eq!(org_cycle(&mut app), "moved");
    assert!(plain_rows(&app)[app.cursor].contains("Child"));
    // Inside a block, as in other text, point goes back to the heading.
    point_to_text(&mut app, "echo block");
    assert_eq!(org_cycle(&mut app), "moved");
    assert!(plain_rows(&app)[app.cursor].contains("Leaf"));
    assert_eq!(app.folded, before);
    // Before the first heading there is no heading to go back to.
    let mut app = App::new("Intro.\n* A\nbody\n", Path::new("intro.org"), 80, 20);
    point_to_text(&mut app, "Intro");
    assert_eq!(org_cycle(&mut app), "Before first heading");
}

const CYCLE_BLOCKS_ORG: &str = "* Top\n:PROPERTIES:\n:ID: top\n:END:\n:LOGBOOK:\n\
                                    - logged note\n:END:\n#+begin_src sh\necho first\n#+end_src\n\
                                    between text\n#+begin_example\nexample line\n#+end_example\n\
                                    #+begin_quote\nquoted line\n#+end_quote\n** Child\nchild body\n\
                                    #+begin_src python\nprint(1)\n#+end_src\n* After\nafter body\n";

/// Put point on the row showing `text` and run `TAB`.
fn cycle_on(app: &mut App, text: &str) -> &'static str {
    point_to_text(app, text);
    org_cycle(app)
}

#[test]
fn org_cycle_toggles_each_kind_of_block() {
    let mut app = App::new(CYCLE_BLOCKS_ORG, Path::new("blocks.org"), 80, 40);
    let rows = |app: &App| plain_rows(app).join("\n");
    for (header, inside) in [
        ("─ sh ", "echo first"),
        ("─ example ", "example line"),
        ("─ quote ", "quoted line"),
    ] {
        assert_eq!(cycle_on(&mut app, header), "FOLDED", "{header}");
        let text = rows(&app);
        let row = &plain_rows(&app)[app.cursor];
        // Point stays on the block's first row, drawn with the mark.
        assert!(row.contains(header) && row.ends_with("╮ ⤷"), "{row}");
        assert!(!text.contains(inside), "{inside}:\n{text}");
        // The text after the block still shows.
        assert!(
            text.contains("between text") && text.contains("Child"),
            "{text}"
        );
        assert_eq!(cycle_on(&mut app, header), "UNFOLDED", "{header}");
        assert!(rows(&app).contains(inside), "{inside}");
        assert!(app.folded.is_empty(), "{:?}", app.folded);
    }
    // The same block folds and opens alone: another stays folded.
    cycle_on(&mut app, "─ sh ");
    cycle_on(&mut app, "─ example ");
    cycle_on(&mut app, "─ sh ");
    let text = rows(&app);
    assert!(
        text.contains("echo first") && !text.contains("example line"),
        "{text}"
    );
}

#[test]
fn org_cycle_toggles_a_drawer_and_d_resets_every_drawer() {
    let mut app = App::new(CYCLE_BLOCKS_ORG, Path::new("blocks.org"), 80, 40);
    let rows = |app: &App| plain_rows(app).join("\n");
    let press_d = |app: &mut App| {
        let (show, folded) = app.toggled_drawers();
        app.folded = folded;
        app.set_show_drawers(show);
    };
    press_d(&mut app);
    assert!(app.show_drawers);
    assert_eq!(cycle_on(&mut app, ":LOGBOOK:"), "FOLDED");
    let text = rows(&app);
    assert!(
        plain_rows(&app)[app.cursor].ends_with(":LOGBOOK: ⤷"),
        "{text}"
    );
    assert!(!text.contains("logged note"), "{text}");
    // Its `:END:` hides with it; the property drawer's shows.
    assert_eq!(text.matches(":END:").count(), 1, "{text}");
    assert_eq!(cycle_on(&mut app, ":PROPERTIES:"), "FOLDED");
    assert!(!rows(&app).contains(":ID:"));
    assert_eq!(cycle_on(&mut app, ":PROPERTIES:"), "UNFOLDED");
    assert!(rows(&app).contains(":ID:"));
    // Drawers shown: `d` hides them all, and drops the drawer's fold.
    cycle_on(&mut app, "─ sh ");
    press_d(&mut app);
    assert!(!app.show_drawers);
    assert!(!rows(&app).contains(":LOGBOOK:"));
    // Drawers hidden: `d` shows them all, the folded one included; a
    // block's fold is not a drawer's and stays.
    press_d(&mut app);
    let text = rows(&app);
    assert!(
        text.contains("logged note") && text.contains(":ID:"),
        "{text}"
    );
    assert!(!text.contains("echo first"), "{text}");
    assert_eq!(app.folded.iter().count(), 1, "{:?}", app.folded);
}

#[test]
fn block_and_drawer_folds_follow_orgs_outline_commands_and_search() {
    let mut app = App::new(CYCLE_BLOCKS_ORG, Path::new("blocks.org"), 80, 40);
    let rows = |app: &App| plain_rows(app).join("\n");
    app.set_show_drawers(true);
    let fold_all = |app: &mut App| {
        for header in [":LOGBOOK:", "─ sh ", "─ example ", "─ python "] {
            assert_eq!(cycle_on(app, header), "FOLDED", "{header}");
        }
    };
    fold_all(&mut app);
    // Folds survive a reflow to another width.
    app.reflow(40, 40);
    let text = rows(&app);
    for hidden in ["logged note", "echo first", "example line", "print(1)"] {
        assert!(!text.contains(hidden), "{hidden}:\n{text}");
    }
    // A heading's SUBTREE opens the outline only, as Org's does.
    assert_eq!(cycle_on(&mut app, "Top"), "FOLDED");
    assert_eq!(cycle_on(&mut app, "Top"), "CHILDREN");
    assert_eq!(cycle_on(&mut app, "Top"), "SUBTREE");
    assert!(!rows(&app).contains("echo first"), "{}", rows(&app));
    assert_eq!(app.folded.iter().count(), 4, "{:?}", app.folded);
    // A match inside a folded block or drawer opens that one alone.
    app.reveal_line_matches("example line", &crate::worker::WorkerPermit::for_test());
    app.reveal_line_matches("logged note", &crate::worker::WorkerPermit::for_test());
    app.reflow(app.width, app.height);
    let text = rows(&app);
    assert!(
        text.contains("example line") && text.contains("logged note"),
        "{text}"
    );
    assert!(!text.contains("echo first"), "{text}");
    // S-TAB's SHOW ALL opens blocks and keeps drawer folds.
    for header in [":LOGBOOK:", "─ example "] {
        assert_eq!(cycle_on(&mut app, header), "FOLDED", "{header}");
    }
    let mut view = GlobalCycle::Overview;
    while view != GlobalCycle::ShowAll {
        let (folded, next) = app.global_cycle_folds().unwrap();
        app.apply_folds(folded, FoldLanding::Heading);
        view = next;
    }
    let text = rows(&app);
    assert!(
        text.contains("echo first") && text.contains("print(1)"),
        "{text}"
    );
    assert!(!text.contains("logged note"), "{text}");
    // `f 0` shows everything, as `org-fold-show-all`: drawers too.
    cycle_on(&mut app, "─ sh ");
    let folded = app.depth_folds(ViewCommand::FoldLevel(0)).unwrap();
    assert!(folded.is_empty(), "{folded:?}");
}

#[test]
fn org_cycle_folds_markdown_fenced_code() {
    let source = "# Code\n\n```sh\necho fenced\n```\n\nafter fence\n";
    let mut app = App::new(source, Path::new("code.md"), 80, 20);
    let rows = |app: &App| plain_rows(app).join("\n");
    assert_eq!(cycle_on(&mut app, "─ sh "), "FOLDED");
    let text = rows(&app);
    assert!(
        !text.contains("echo fenced") && text.contains("after fence"),
        "{text}"
    );
    assert!(plain_rows(&app)[app.cursor].ends_with("╮ ⤷"), "{text}");
    assert_eq!(cycle_on(&mut app, "─ sh "), "UNFOLDED");
    assert!(rows(&app).contains("echo fenced"));
}

#[test]
fn folding_a_block_keeps_the_highlighting_of_the_others() {
    let mut app = App::new(CYCLE_BLOCKS_ORG, Path::new("blocks.org"), 80, 40);
    let python = |app: &App| {
        app.view
            .code_blocks
            .iter()
            .position(|block| plain_rows(app)[block.start_row].contains("─ python "))
            .unwrap()
    };
    let row = app.view.code_blocks[python(&app)].start_row + 1;
    app.highlighted_code_line(row);
    assert!(app.highlighted_code[python(&app)].is_some());
    assert_eq!(cycle_on(&mut app, "─ sh "), "FOLDED");
    // The python block moved up a few rows and kept its cache; a new
    // render's caches start empty.
    let index = python(&app);
    assert_eq!(app.view.code_blocks.len(), 1);
    assert!(app.highlighted_code[index].is_some());
    // A width change highlights again.
    app.reflow(60, 40);
    assert!(app.highlighted_code[python(&app)].is_none());
}

#[test]
fn a_staged_block_fold_keeps_point_on_the_block() {
    let filler = "* Filler\n".to_owned() + &"filler text line\n".repeat(5000);
    let source = format!("{CYCLE_BLOCKS_ORG}{filler}");
    assert!(source.len() > 64 * 1024);
    let mut app = App::new(&source, Path::new("blocks.org"), 80, 30);
    point_to_text(&mut app, "─ example ");
    let line = app.view.source_first_lines[app.cursor];
    let CycleAt::Folds(folded, landing, state) = app.cycle_at_point() else {
        panic!("no fold change");
    };
    assert_eq!((landing, state), (FoldLanding::Point, "FOLDED"));
    let (_, _, anchor) = app.staged_fold_change(folded, landing).unwrap();
    assert_eq!(anchor, line);
}

const CYCLE_LIST_ORG: &str = "* Tasks\n- first\n  first text\n  - sub one\n    sub text\n\
                                  \x20 - sub two\n    - deep\n- second\n- third\n  third text\n\
                                  * After\nafter body\n";

#[test]
fn org_cycle_rotates_a_list_item_with_sub_items() {
    let mut app = App::new(CYCLE_LIST_ORG, Path::new("list.org"), 80, 30);
    let rows = |app: &App| plain_rows(app).join("\n");
    point_to_text(&mut app, "first");
    assert_eq!(org_cycle(&mut app), "FOLDED");
    let text = rows(&app);
    assert!(text.contains("first ⤷"), "{text}");
    for hidden in ["first text", "sub one", "sub two", "deep"] {
        assert!(!text.contains(hidden), "{hidden}:\n{text}");
    }
    // The next item and the heading after the list still show.
    assert!(text.contains("second") && text.contains("After"), "{text}");
    assert!(plain_rows(&app)[app.cursor].contains("first"));
    assert_eq!(org_cycle(&mut app), "CHILDREN");
    let text = rows(&app);
    // Its text and its direct sub-items show, each folded.
    assert!(text.contains("first text"), "{text}");
    assert!(
        text.contains("sub one ⤷") && text.contains("sub two ⤷"),
        "{text}"
    );
    assert!(
        !text.contains("sub text") && !text.contains("deep"),
        "{text}"
    );
    assert_eq!(org_cycle(&mut app), "SUBTREE");
    let text = rows(&app);
    for shown in ["first text", "sub text", "deep"] {
        assert!(text.contains(shown), "{shown}:\n{text}");
    }
    assert!(!text.contains('⤷'), "{text}");
    assert!(app.folded.is_empty());
    assert!(plain_rows(&app)[app.cursor].contains("first"));
    // One line: nothing to fold. Text but no sub-items: it toggles.
    point_to_text(&mut app, "second");
    assert_eq!(org_cycle(&mut app), "EMPTY ENTRY");
    point_to_text(&mut app, "third");
    assert_eq!(org_cycle(&mut app), "FOLDED");
    assert!(!rows(&app).contains("third text"));
    assert_eq!(org_cycle(&mut app), "SUBTREE");
    assert!(rows(&app).contains("third text"));
}

#[test]
fn org_cycle_folds_an_item_with_indented_body_text() {
    let body = "  Apples are grown in orchards and kept in cold stores\n  over the winter.\n";
    for (name, head, bullet) in [
        ("a.org", "", "- Fruit"),
        ("b.org", "* Food\n", "- Fruit"),
        ("c.md", "", "- Fruit"),
        ("d.md", "# Food\n\n", "- Fruit"),
        ("e.org", "* Food\n", "1. Fruit"),
        ("f.org", "* Food\nIntro text.\n\n", "+ Fruit"),
        (
            "g.org",
            "* Food\n:PROPERTIES:\n:ID: x\n:END:\nIntro.\n",
            "- [ ] Fruit",
        ),
        ("h.org", "* Food\n", "- Fruit :: tasty"),
        ("i.md", "# Food\n\nIntro.\n\n", "* Fruit"),
        ("j.md", "# Food\n\n", "1. Fruit"),
        ("k.org", "* TODO Food :tag:\n", "- Fruit"),
    ] {
        let source = format!("{head}{bullet}\n{body}- Bread\n");
        let mut app = App::new(&source, Path::new(name), 100, 20);
        let rows = |app: &App| plain_rows(app).join("\n");
        point_to_text(&mut app, "Fruit");
        assert_eq!(org_cycle(&mut app), "FOLDED", "{name}:\n{}", rows(&app));
        assert!(!rows(&app).contains("Apples"), "{name}");
        assert_eq!(org_cycle(&mut app), "SUBTREE", "{name}");
        assert!(rows(&app).contains("winter."), "{name}\n{}", rows(&app));
        point_to_text(&mut app, "Bread");
        assert_eq!(org_cycle(&mut app), "EMPTY ENTRY", "{name}");
    }
}

#[test]
fn org_cycle_folds_a_markdown_item_holding_a_fenced_block() {
    let source = "# Food\n\n- Fruit\n  ```sh\n  ls\n  ```\n- Bread\n";
    let mut app = App::new(source, Path::new("food.md"), 100, 20);
    let rows = |app: &App| plain_rows(app).join("\n");
    point_to_text(&mut app, "Fruit");
    assert_eq!(org_cycle(&mut app), "FOLDED", "{}", rows(&app));
    assert!(!rows(&app).contains("ls"), "{}", rows(&app));
    assert_eq!(org_cycle(&mut app), "SUBTREE");
    assert!(rows(&app).contains("ls"), "{}", rows(&app));
    point_to_text(&mut app, "Bread");
    assert_eq!(org_cycle(&mut app), "EMPTY ENTRY");
}

#[test]
fn org_cycle_folds_markdown_list_items() {
    let source = "# List\n\n- first\n  first text\n  - sub\n    sub text\n- second\n";
    let mut app = App::new(source, Path::new("list.md"), 80, 20);
    let rows = |app: &App| plain_rows(app).join("\n");
    point_to_text(&mut app, "first");
    assert_eq!(org_cycle(&mut app), "FOLDED");
    let text = rows(&app);
    assert!(
        text.contains("first ⤷") && !text.contains("first text"),
        "{text}"
    );
    assert!(text.contains("second"), "{text}");
    assert_eq!(org_cycle(&mut app), "CHILDREN");
    let text = rows(&app);
    assert!(
        text.contains("first text") && text.contains("sub ⤷"),
        "{text}"
    );
    assert!(!text.contains("sub text"), "{text}");
    assert_eq!(org_cycle(&mut app), "SUBTREE");
    assert!(rows(&app).contains("sub text"));
}

#[test]
fn item_folds_survive_reflow_and_open_for_search_and_show_all() {
    let mut app = App::new(CYCLE_LIST_ORG, Path::new("list.org"), 80, 30);
    let rows = |app: &App| plain_rows(app).join("\n");
    point_to_text(&mut app, "first");
    assert_eq!(org_cycle(&mut app), "FOLDED");
    app.reflow(40, 30);
    assert!(!rows(&app).contains("sub text"), "{}", rows(&app));
    // A match inside the folded item opens it.
    app.reveal_line_matches("sub text", &crate::worker::WorkerPermit::for_test());
    app.reflow(app.width, app.height);
    let text = rows(&app);
    assert!(
        text.contains("sub text") && text.contains("first text"),
        "{text}"
    );
    // A heading's SUBTREE opens the items in it, as Org shows all.
    point_to_text(&mut app, "first");
    assert_eq!(org_cycle(&mut app), "FOLDED");
    point_to_text(&mut app, "Tasks");
    assert_eq!(org_cycle(&mut app), "FOLDED");
    assert_eq!(org_cycle(&mut app), "SUBTREE");
    assert!(app.folded.is_empty(), "{:?}", app.folded);
    // `f 0` shows everything, items included.
    point_to_text(&mut app, "first");
    assert_eq!(org_cycle(&mut app), "FOLDED");
    let folded = app.depth_folds(ViewCommand::FoldLevel(0)).unwrap();
    assert!(folded.is_empty(), "{folded:?}");
    app.apply_folds(folded, FoldLanding::Heading);
    // S-TAB's SHOW ALL opens them too.
    point_to_text(&mut app, "first");
    assert_eq!(org_cycle(&mut app), "FOLDED");
    let mut view = GlobalCycle::Overview;
    while view != GlobalCycle::ShowAll {
        let (folded, next) = app.global_cycle_folds().unwrap();
        app.apply_folds(folded, FoldLanding::Heading);
        view = next;
    }
    assert!(app.folded.is_empty(), "{:?}", app.folded);
}

#[test]
fn a_staged_item_fold_keeps_point_on_the_item() {
    let filler = "* Filler\n".to_owned() + &"filler text line\n".repeat(5000);
    let source = format!("{CYCLE_LIST_ORG}{filler}");
    assert!(source.len() > 64 * 1024);
    let mut app = App::new(&source, Path::new("list.org"), 80, 30);
    point_to_text(&mut app, "first");
    // The row joins the item's first line and its text: it anchors on
    // the first, which stays shown.
    let line = app.view.source_first_lines[app.cursor];
    assert_ne!(line, app.view.source_lines[app.cursor]);
    let CycleAt::Folds(folded, landing, state) = app.cycle_at_point() else {
        panic!("no fold change");
    };
    assert_eq!((landing, state), (FoldLanding::Point, "FOLDED"));
    let (_, _, anchor) = app.staged_fold_change(folded, landing).unwrap();
    assert_eq!(anchor, line);
}

#[test]
fn org_cycle_works_on_markdown_headings() {
    let source = "# Top\n\ntext\n\n## Child\n\nchild text\n";
    let mut app = App::new(source, Path::new("cycle.md"), 80, 20);
    point_to_text(&mut app, "Top");
    assert_eq!(org_cycle(&mut app), "FOLDED");
    assert_eq!(org_cycle(&mut app), "CHILDREN");
    let text = plain_rows(&app).join("\n");
    assert!(
        text.contains("text") && !text.contains("child text"),
        "{text}"
    );
}

#[test]
fn org_shifttab_cycles_overview_contents_show_all() {
    let mut app = App::new(FOUR_LEVELS_ORG, Path::new("levels.org"), 80, 24);
    let rows = |app: &App| plain_rows(app).join("\n");
    let shifttab = |app: &mut App| {
        let (folded, view) = app.global_cycle_folds().unwrap();
        app.apply_folds(folded, FoldLanding::Heading);
        view
    };
    assert_eq!(shifttab(&mut app), GlobalCycle::Overview);
    let text = rows(&app);
    assert!(text.contains("One ⤷") && text.contains("Other ⤷"), "{text}");
    assert!(
        !text.contains("Two") && !text.contains("one body"),
        "{text}"
    );
    assert_eq!(shifttab(&mut app), GlobalCycle::Contents);
    let text = rows(&app);
    for heading in ["One", "Two", "Three", "Four", "Other"] {
        assert!(text.contains(heading), "{heading}:\n{text}");
    }
    assert!(!text.contains("body"), "{text}");
    assert_eq!(shifttab(&mut app), GlobalCycle::ShowAll);
    assert!(rows(&app).contains("four body"));
    assert!(app.folded.is_empty());
    assert_eq!(shifttab(&mut app), GlobalCycle::Overview);
}

#[test]
fn org_shifttab_in_a_narrowed_subtree_keeps_other_folds() {
    let mut app = App::new(FOUR_LEVELS_ORG, Path::new("levels.org"), 80, 24);
    let other = outline_offset(&app, "Other");
    app.folded.insert(other);
    point_to_text(&mut app, "One");
    app.zoom_content().unwrap();
    let (folded, view) = app.global_cycle_folds().unwrap();
    assert_eq!(view, GlobalCycle::Overview);
    // The subtree's top heading is its level 1.
    assert_eq!(folded.get(outline_offset(&app, "One")), Some(Fold::Subtree));
    assert_eq!(folded.get(other), Some(Fold::Subtree));
    app.apply_folds(folded, FoldLanding::Heading);
    let (folded, view) = app.global_cycle_folds().unwrap();
    assert_eq!(view, GlobalCycle::Contents);
    assert_eq!(folded.get(other), Some(Fold::Subtree));
}

#[test]
fn large_file_org_cycle_goes_through_the_staged_fold_path() {
    let mut source = String::from("* Big\n** Inner\n");
    for line in 0..400 {
        source.push_str(&format!("Body line {line} {}\n", "x".repeat(200)));
    }
    source.push_str("* Second\nTail\n");
    assert!(source.len() > 64 * 1024);
    let app = App::new(&source, Path::new("big.org"), 80, 24);
    let [big, inner, second] = ["Big", "Inner", "Second"].map(|t| outline_offset(&app, t));
    let mut nav =
        crate::tui::navigation::Navigation::new(app, None, false, Path::new("big.org").to_owned());
    run_org_cycle(&mut nav, ViewCommand::OrgShifttab);
    assert!(nav.stage_rx.is_some());
    assert_eq!(nav.app.folded, Folds::from([big, inner, second]));
    assert_eq!(nav.app.echo_message.as_deref(), Some("OVERVIEW"));
}

// Test-only observation of the planner's heading/item entries and input folds.
thread_local! {
    static PLANNING_WORK: std::cell::Cell<[usize; 3]> = const { std::cell::Cell::new([0; 3]) };
}

pub(crate) fn record_work(kind: usize, count: usize) {
    PLANNING_WORK.with(|work| {
        let mut value = work.get();
        value[kind] += count;
        work.set(value);
    });
}

fn planned_work(app: &App) -> ([usize; 3], usize) {
    PLANNING_WORK.with(|work| work.set([0; 3]));
    let (plan, bytes) = crate::org_scan::tests::source_bytes_during(|| app.cycle_at_point());
    assert!(matches!(plan, CycleAt::Folds(..)));
    (PLANNING_WORK.with(std::cell::Cell::get), bytes)
}

#[test]
fn tab_planning_source_visits_do_not_scale_with_hidden_text_or_item_position() {
    let mut old_body_visits = Vec::new();
    for copies in [100, 200] {
        let source = format!(
            "* Root\n** Child\n{}- late item\n  continuation\n  - nested\n",
            "#+caption: hidden metadata\n".repeat(copies)
        );
        // Negative control: the original UI path called this source query
        // for each descendant body. Hidden keyword-only prefixes force it
        // to scan to the late item instead of stopping at the first line.
        let child = source.find("** Child").unwrap();
        let (_, visits) = crate::org_scan::tests::source_bytes_during(|| {
            assert!(crate::org_scan::entry_shows_text(&source[child..], false));
        });
        old_body_visits.push(visits);
        let mut app = App::new(&source, Path::new("scaling.org"), 100, 30);
        app.apply_folds(Folds::from([0]), FoldLanding::Point);
        point_to_text(&mut app, "Root");
        let (work, bytes) = planned_work(&app);
        assert_eq!(bytes, 0, "heading source visits at size {copies}");
        assert_eq!(work, [2, 0, 1]);
        let (_, bytes) = crate::org_scan::tests::source_bytes_during(|| {
            assert!(app.global_cycle_folds().is_ok());
            assert!(app.depth_folds(ViewCommand::FoldLevel(2)).is_ok());
        });
        assert_eq!(bytes, 0, "global/depth source visits");
        app.apply_folds(Folds::new(), FoldLanding::Point);
        // Select the same item through its source row after jumping there.
        point_to_text(&mut app, "late item");
        let (work, bytes) = planned_work(&app);
        assert_eq!(bytes, 0, "late item source visits at size {copies}");
        assert_eq!(work, [0, 2, 0]);
    }
    assert!(old_body_visits[1] > old_body_visits[0] * 19 / 10);
}

#[test]
fn tab_planning_entry_work_remains_proportional_to_outline_items_and_folds() {
    for count in [10, 20] {
        let source = format!("* Root\n{}", "** Child\n- item\n  - nested\n".repeat(count));
        let mut app = App::new(&source, Path::new("entries.org"), 100, 30);
        point_to_text(&mut app, "Root");
        for item in app.outline.iter().skip(1) {
            app.folded.set(item.offset, Some(Fold::Subtree));
        }
        let (work, bytes) = planned_work(&app);
        assert_eq!(bytes, 0);
        assert_eq!(work, [count + 1, 0, count]);
        let source = format!("* Root\n- item\n{}", "  - child\n".repeat(count));
        let mut app = App::new(&source, Path::new("items.org"), 100, 30);
        point_to_text(&mut app, "item");
        assert_eq!(planned_work(&app), ([0, count + 1, 0], 0));
    }
}

#[test]
fn tab_uses_the_rendered_generic_drawer_item_structure() {
    let source = crate::test_fixtures::GENERIC_DRAWER_ITEMS;
    let mut app = App::new(source, Path::new("canonical-items.org"), 100, 30);
    let rows = plain_rows(&app).join("\n");
    assert!(rows.contains("outer") && rows.contains("after"));
    assert!(!rows.contains("inner") && !rows.contains("more"));
    point_to_text(&mut app, "outer");
    assert_eq!(planned_work(&app), ([0, 2, 0], 0));
    assert_eq!(org_cycle(&mut app), "FOLDED");
    assert!(!plain_rows(&app).join("\n").contains("after"));
    assert_eq!(org_cycle(&mut app), "CHILDREN");
    assert!(plain_rows(&app).join("\n").contains("after"));
}

#[test]
fn warm_tab_planning_allocation_ceiling() {
    let mut app = App::new(CYCLE_LIST_ORG, Path::new("allocations.org"), 100, 30);
    point_to_text(&mut app, "first");
    let _ = app.cycle_at_point();
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        std::hint::black_box(app.cycle_at_point());
    });
    // Entry materialization and fold mutation remain scoped planning debt.
    assert!(
        allocations <= 4,
        "TAB planning allocated {allocations} times"
    );
}

#[test]
fn tab_folds_literal_heading_text_inside_the_published_root_body() {
    for (mode, path) in [
        (&crate::document::mode::MARKDOWN_MODE, "protected.md"),
        (&crate::document::mode::ORG_MODE, "protected.org"),
    ] {
        let document = crate::document::OutlineDocument::from_projection(
            mode,
            crate::test_fixtures::protected_syntax_projection(),
        )
        .unwrap();
        let root = document.find("* Root").unwrap();
        let section = document.section(root..document.len());
        for (view, width) in [
            (&document, 100),
            (&document, 54),
            (&section, 100),
            (&section, 54),
        ] {
            let mut app = App::from_document(view, Path::new(path), width, 30);
            point_to_text(&mut app, "Root");
            assert!(plain_rows(&app).join("\n").contains("Literal body"));
            assert_eq!(planned_work(&app), ([1, 0, 0], 0));
            assert_eq!(org_cycle(&mut app), "FOLDED");
            assert!(
                !plain_rows(&app).join("\n").contains("Literal body"),
                "{path}"
            );
            assert_eq!(org_cycle(&mut app), "SUBTREE");
            assert!(plain_rows(&app).join("\n").contains("Literal body"));
        }
    }
}

#[test]
fn protected_heading_text_uses_canonical_body_and_subtree_boundaries() {
    let mut projection = crate::test_fixtures::protected_syntax_projection();
    projection
        .text
        .to_mut()
        .push_str("After literal.\n** Child\nChild body.\n* Sibling\nSibling body.\n");
    let document = crate::document::OutlineDocument::from_projection(
        &crate::document::mode::ORG_MODE,
        projection,
    )
    .unwrap();
    let root = document.find("* Root").unwrap();
    let section = document.section(root..document.len());
    for (view, width) in [
        (&document, 100),
        (&document, 54),
        (&section, 100),
        (&section, 54),
    ] {
        let root = view.find("* Root").unwrap();
        let mut app = App::from_document(view, Path::new("protected.org"), width, 30);
        for (fold, body_visible, child_visible) in [
            (Fold::Subtree, false, false),
            (Fold::Body, false, true),
            (Fold::Children, true, false),
        ] {
            let mut folds = Folds::new();
            folds.set(root, Some(fold));
            app.apply_folds(folds, FoldLanding::Heading);
            let text = plain_rows(&app).join("\n");
            for body in ["Literal body", "After literal."] {
                assert_eq!(text.contains(body), body_visible, "{fold:?}: {text}");
            }
            assert_eq!(
                text.contains("Child body."),
                child_visible,
                "{fold:?}: {text}"
            );
            assert!(text.contains("Sibling body."), "{fold:?}: {text}");
        }
    }
}
