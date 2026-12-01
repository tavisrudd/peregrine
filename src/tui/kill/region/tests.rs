use super::*;
use crate::document::{
    OutlineDocument,
    mode::{MARKDOWN_MODE, ORG_MODE},
};
use crate::folds::Fold;
use crate::position::Affinity;
use crate::tui::buffer::{CommandEffects, SelectedView};
use crate::tui::frame_state::{Fixture, session};
use crate::tui::keymap::Command;
use crate::tui::kill::region::collect_with;
use crate::tui::mark_state;
use crate::tui::presenter::clipboard_sequence;
use crate::tui::{App, FileLink, SourceView};
use std::{fs, io, path::Path, time::Instant};

fn all(view: &mut dyn SelectedView, visible: bool) -> String {
    let range = view.command_accessible_range().unwrap();
    view.command_region_text(range, visible).unwrap()
}

#[test]
fn org_and_markdown_copy_descriptions_and_emphasis() {
    for width in [100, 54] {
        for (mode, name, text) in [
            (
                &ORG_MODE,
                "note.org",
                "* Trip notes\nPack *warm clothes* and [[https://example.com][a map]] for λ.\n",
            ),
            (
                &MARKDOWN_MODE,
                "note.md",
                "# Trip notes\nPack **warm clothes** and [a map](https://example.com) for λ.\n",
            ),
        ] {
            let path = Path::new(name);
            let doc = OutlineDocument::from_source(mode, text, path);
            let mut view = App::from_document(&doc, path, width, 30);
            for visible in [true, false] {
                assert_eq!(
                    all(&mut view, visible),
                    "●Trip notes\nPack warm clothes and a map for λ.\n"
                );
            }
            let source = view.command_source().unwrap().0;
            let start = source.find("warm").unwrap();
            let end = start + "warm clothes".len();
            assert_eq!(
                view.command_region_text(start..end, false).unwrap(),
                "warm clothes"
            );
        }
    }
}

#[test]
fn folded_org_uses_a_private_slice_and_visible_copy_keeps_folds() {
    let text = "* Trip\nPacking list.\n** Clothing\nBring *boots* and [[https://example.com][a coat]].\n* Work\nReview notes.\n";
    for width in [100, 54] {
        let mut view = App::new(text, Path::new("trip.org"), width, 30);
        let child = text.find("** Clothing").unwrap();
        view.folded.set(child, Some(Fold::Subtree));
        view.reflow(width, 30);
        let before = view.view.text.clone();
        let visible = all(&mut view, true);
        assert!(!visible.contains("boots"), "{visible:?}");
        let full = all(&mut view, false);
        assert!(
            full.contains("Clothing\nBring boots and a coat.\n"),
            "{full:?}"
        );
        assert_eq!(view.folded.get(child), Some(Fold::Subtree));
        assert_eq!(view.view.text, before);
        let from = text.find("boots").unwrap();
        assert_eq!(
            view.command_region_text(from..from + 5, false).unwrap(),
            "boots"
        );
    }
}

#[test]
fn wrap_space_is_preserved_at_phone_width() {
    let paragraph = "A walker carries warm clothes and a map while following the river through the valley to the cabin.";
    let mut view = App::new(paragraph, Path::new("walk.org"), 54, 30);
    assert!(view.view.row_count() > 1);
    assert_eq!(all(&mut view, false), paragraph);
}

#[test]
fn source_newline_at_wrap_joins_paragraph() {
    let mut failures = Vec::new();
    for width in [54, 100] {
        for (mode, name) in [(&ORG_MODE, "note.org"), (&MARKDOWN_MODE, "note.md")] {
            let first = "a".repeat(if width == 54 { 53 } else { 80 });
            let text = format!("{first}\ncontinued text.\n");
            let expected = format!("{first} continued text.\n");
            let path = Path::new(name);
            let doc = OutlineDocument::from_source(mode, &text, path);
            let mut view = App::from_document(&doc, path, width, 30);
            assert_eq!(
                view.view
                    .position_at_plain_byte_with_affinity(&doc, 0, 0, first.len(), Affinity::After,)
                    .unwrap()
                    .byte(),
                first.len()
            );
            assert_eq!(
                view.view
                    .position_at_plain_byte_with_affinity(&doc, 0, 1, 0, Affinity::Before,)
                    .unwrap()
                    .byte(),
                first.len() + 1
            );
            for visible in [false, true] {
                let actual = all(&mut view, visible);
                if actual != expected {
                    failures.push(format!(
                        "{name}, width {width}, visible {visible}: {actual:?}"
                    ));
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn literal_and_list_item_boundaries_keep_newlines() {
    for width in [54, 100] {
        let first = "a".repeat(if width == 54 { 53 } else { 80 });
        let text = format!(
            "#+begin_example\n{first}\ncontinued text.\n#+end_example\n\n- {first}\n- Next item.\n"
        );
        let mut view = App::new(&text, Path::new("note.org"), width, 30);
        for visible in [false, true] {
            let copied = all(&mut view, visible);
            assert!(
                copied.contains(&format!("{first}\ncontinued text.")),
                "{width}: {copied:?}"
            );
            assert!(
                copied.contains(&format!("{first}\n– Next item.")),
                "{width}: {copied:?}"
            );
        }
    }
}

#[test]
fn blank_line_keeps_paragraphs_separate() {
    for width in [54, 100] {
        for (mode, name) in [(&ORG_MODE, "note.org"), (&MARKDOWN_MODE, "note.md")] {
            let text = "First paragraph.\n\nSecond paragraph.\n";
            let path = Path::new(name);
            let doc = OutlineDocument::from_source(mode, text, path);
            let mut view = App::from_document(&doc, path, width, 30);
            for visible in [false, true] {
                assert_eq!(all(&mut view, visible), text);
            }
        }
    }
}

#[test]
fn review_boundaries_match_rendered_lines() {
    let mut failures = Vec::new();
    for width in [54, 100] {
        for (mode, name, text, expected) in [
            (
                &MARKDOWN_MODE,
                "hard.md",
                "A  \ncontinued.\n",
                "A\ncontinued.\n",
            ),
            (
                &MARKDOWN_MODE,
                "quote.md",
                "> A\n> continued.\n",
                "> A\n> continued.\n",
            ),
            (
                &ORG_MODE,
                "fixed.org",
                ": A\n: continued\n",
                ": A\n: continued\n",
            ),
            (&ORG_MODE, "rule.org", "A\n-----\n", "A\n-----\n"),
            (
                &ORG_MODE,
                "nested.org",
                "- top\n  - A\n  parent continued.\n",
                "– top\n  – A\nparent continued.\n",
            ),
        ] {
            let path = Path::new(name);
            let doc = OutlineDocument::from_source(mode, text, path);
            let mut view = App::from_document(&doc, path, width, 30);
            for visible in [false, true] {
                let copied = all(&mut view, visible);
                if copied != expected {
                    failures.push(format!("{name} {width} {visible}: {copied:?}"));
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn soft_breaks_preserve_join_edges_and_crlf() {
    for width in [54, 100] {
        for (mode, name) in [(&ORG_MODE, "note.org"), (&MARKDOWN_MODE, "note.md")] {
            for newline in ["\n", "\r\n"] {
                let first = "a".repeat(if width == 54 { 53 } else { 80 });
                let text = format!("{first}{newline}continued text.\n");
                let path = Path::new(name);
                let doc = OutlineDocument::from_source(mode, &text, path);
                let mut view = App::from_document(&doc, path, width, 30);
                for visible in [false, true] {
                    assert_eq!(
                        all(&mut view, visible),
                        format!("{first} continued text.\n")
                    );
                    assert_eq!(
                        view.command_region_text(0..first.len(), visible).unwrap(),
                        first
                    );
                    let source = view.command_source().unwrap().0;
                    let continuation = source.find("continued text.").unwrap();
                    let end = view.command_accessible_range().unwrap().end;
                    assert_eq!(
                        view.command_region_text(continuation..end, visible)
                            .unwrap(),
                        "continued text.\n"
                    );
                }
            }
        }
    }
}

#[test]
fn list_continuations_and_footnote_copy_as_rendered() {
    for width in [54, 100] {
        for (mode, name, text, expected) in [
            (
                &MARKDOWN_MODE,
                "lazy.md",
                "- A walker carries warm clothes and follows a path\nthrough the valley.\n",
                "– A walker carries warm clothes and follows a path through the valley.\n",
            ),
            (
                &ORG_MODE,
                "nested.org",
                "- Top\n  - A walker carries warm clothes and follows a path\n    through the valley.\n",
                "– Top\n  – A walker carries warm clothes and follows a path through the valley.\n",
            ),
            (
                &ORG_MODE,
                "foot.org",
                "[fn:1] A walker carries warm clothes and follows a path\nthrough the valley.\n",
                "[fn:1] A walker carries warm clothes and follows a path through the valley.\n",
            ),
        ] {
            let path = Path::new(name);
            let doc = OutlineDocument::from_source(mode, text, path);
            let mut view = App::from_document(&doc, path, width, 30);
            for visible in [false, true] {
                assert_eq!(
                    all(&mut view, visible),
                    expected,
                    "{name}, width {width}, visible {visible}"
                );
            }
        }
    }
}

#[test]
fn narrowed_section_copies_a_folded_paragraph_at_nonzero_base() {
    let prefix = "Outside before.\n";
    let first = "a".repeat(45);
    let text = format!("{prefix}* Scope\n** Folded\n{first}\ncontinued text.\n* Outside\n");
    let path = Path::new("section.org");
    let whole = OutlineDocument::from_source(&ORG_MODE, &text, path);
    let section = whole.section(prefix.len()..text.len());
    let mut view = App::from_document(&section, path, 54, 30);
    assert_eq!(view.source_byte_base, prefix.len());
    view.select_heading(0);
    view.zoom_content().unwrap();
    let child = section.find("** Folded").unwrap();
    view.folded.set(child, Some(Fold::Subtree));
    view.reflow(54, 30);
    let copied = all(&mut view, false);
    assert!(
        copied.contains(&format!("{first} continued text.")),
        "{copied:?}"
    );
    assert!(!copied.contains("Outside"));
    assert!(!all(&mut view, true).contains("continued text."));
}

#[test]
fn oversized_unproved_join_keeps_newline() {
    use crate::position::SnapshotPosition;
    struct Rows(usize);
    struct Row {
        start: usize,
        text: &'static str,
    }
    impl SearchTextProducer for Row {
        fn displayed_text(&self) -> &str {
            self.text
        }
        fn displayed_runs(&self, runs: &mut Vec<Run>) {
            runs.push(Run {
                kind: Kind::Copied,
                rendered: 0..self.text.len(),
                source: self.start..self.start + self.text.len(),
            });
        }
        fn proved_row_start(&self) -> Option<SnapshotPosition> {
            None
        }
        fn proved_boundary(&self, _: usize, _: Affinity) -> Option<SnapshotPosition> {
            None
        }
    }
    impl SearchRows for Rows {
        type Producer<'a> = Row;
        fn row_range(&self) -> Range<usize> {
            0..2
        }
        fn producer(&mut self, row: usize, _: bool) -> Option<Row> {
            Some(if row == 0 {
                Row {
                    start: 0,
                    text: "one",
                }
            } else {
                Row {
                    start: self.0,
                    text: "two",
                }
            })
        }
    }
    let source = format!("one\n{}two", " ".repeat(4096));
    let next = source.len() - 3;
    let mut rows = Rows(next);
    assert_eq!(
        collect_with(&mut rows, &source, 0..source.len(), |_, _| false).unwrap(),
        "one\ntwo"
    );
}

#[test]
fn emphasized_words_keep_their_wrap_separators() {
    let plain = "A walker carries warm clothes and a map while following the river through the valley to the cabin.";
    let marked = plain
        .split(' ')
        .map(|word| format!("*{word}*"))
        .collect::<Vec<_>>()
        .join(" ");
    for width in [54, 45] {
        let mut view = App::new(&marked, Path::new("walk.org"), width, 30);
        assert!(view.view.row_count() > 1);
        for visible in [false, true] {
            assert_eq!(all(&mut view, visible), plain, "width {width}");
        }
    }
}

#[test]
fn a_link_at_a_wrap_keeps_its_word_separator() {
    let plain = "A walker carries warm clothes and a map while following the river through the valley to the cabin.";
    let marked = plain.replace("to the cabin", "[[https://example.com/x][to the cabin]]");
    for width in [45, 54] {
        let mut view = App::new(&marked, Path::new("walk.org"), width, 30);
        for visible in [false, true] {
            assert_eq!(all(&mut view, visible), plain, "width {width}");
        }
    }
}

#[test]
fn a_partial_document_refuses_copy_without_writing_the_clipboard() {
    let fixture = Fixture::new("region-partial");
    let text = (0..200)
        .map(|n| format!("* Heading {n}\nBody {n}.\n"))
        .collect::<String>();
    fs::write(fixture.path("a.org"), text).unwrap();
    let mut runtime = session(&fixture, 54);
    mark_state::run(
        runtime.navigation.selected_view_mut(),
        Command::MarkWholeBuffer,
        false,
    );
    runtime.navigation.app.partial_render = true;
    for visible in [false, true] {
        let mut output = Vec::new();
        run(&mut runtime, &mut output, visible);
        assert!(
            output.is_empty(),
            "partial rendering must never copy a prefix"
        );
        assert!(
            runtime
                .navigation
                .selected_view()
                .region_marks()
                .unwrap()
                .active()
        );
        assert_eq!(
            runtime.navigation.selected_view().echo_message().unwrap().0,
            "Not copied: document rendering is incomplete"
        );
    }
}

#[test]
fn generated_rows_precede_body_and_raw_drawer_is_distinct() {
    let text = "* COMMENT meta\n:PROPERTIES:\n:CARD_ID: C1439\n:TODO_STATE: TODO\n:GROUPS: C1461 C1472\n:DEPENDS_ON: C1438\n:END:\n#+title: Copy *notes*\n* Work\nKeep this body.\n";
    for width in [100, 54] {
        let mut view = App::new(text, Path::new("card.org"), width, 30);
        mark_state::run(&mut view, Command::MarkWholeBuffer, false);
        assert_eq!(view.command_source().unwrap().1, 0);
        assert!(!view.show_drawers);
        let end = view.command_accessible_range().unwrap().end;
        mark_state::run(&mut view, Command::ExchangePointAndMark, false);
        assert_eq!(view.command_source().unwrap().1, end);
        mark_state::run(&mut view, Command::ExchangePointAndMark, false);
        assert_eq!(view.command_source().unwrap().1, 0);
        let copied = all(&mut view, false);
        assert!(
            copied.starts_with("Title: TODO Copy notes\nGroups: C1461, C1472\nDepends on: C1438\n"),
            "{copied:?}"
        );
        assert!(!copied.contains(":GROUPS:"));
        view.show_drawers = true;
        view.reflow(width, 30);
        let copied = all(&mut view, true);
        assert!(copied.starts_with("Title: TODO Copy notes\n"), "{copied:?}");
        assert!(copied.contains(":GROUPS: C1461 C1472"), "{copied:?}");
        assert!(copied.find("Groups:").unwrap() < copied.find(":GROUPS:").unwrap());
    }
}

#[test]
fn included_text_copies_the_prepared_occurrence() {
    let host = "* Trip\nSee [[https://example.com][the route]].\n* Supplies\n#+BEGIN: pere-query :scope \".\" :entries files :query \"(contains GROUPS \\\"C14\\\")\" :format include\n#+END:\n";
    let member = "* COMMENT meta\n:PROPERTIES:\n:GROUPS: C14\n:END:\n* Clothing\nBring *boots*.\n";
    let fixture = Fixture::new("region-include");
    let path = fixture.path("host.org");
    fs::write(&path, host).unwrap();
    fs::write(fixture.path("member.org"), member).unwrap();
    let doc = OutlineDocument::from_source(&ORG_MODE, host, &path);
    assert!(doc.contains("boots"));
    fs::write(fixture.path("member.org"), "Changed on disk").unwrap();
    for width in [100, 54] {
        let mut view = App::from_document(&doc, &path, width, 30);
        assert!(all(&mut view, false).contains("Bring boots."));
    }
}

#[test]
fn nested_list_keeps_item_indentation_and_joins_wrapped_items() {
    let text = "- Parent carries the supplies needed for the long walk along the river today.\n  - Child carries a map and follows the path through the valley toward the cabin.\n    - Grandchild carries water and watches the clouds above the distant mountains.\n";
    for width in [100, 54] {
        let mut view = App::new(text, Path::new("list.org"), width, 30);
        let copied = all(&mut view, true);
        assert_eq!(
            copied,
            "– Parent carries the supplies needed for the long walk along the river today.\n  – Child carries a map and follows the path through the valley toward the cabin.\n    – Grandchild carries water and watches the clouds above the distant mountains.\n",
            "width {width}"
        );
    }
}

#[test]
fn tables_copy_cells_and_skip_rule_rows() {
    for (mode, name, text) in [
        (
            &ORG_MODE,
            "table.org",
            "| Name | Route | Note |\n|------+-------+------|\n| Alice | [[https://example.com][A long route through the valley toward the mountain]] | |\n| Bob | South | Ready |\n",
        ),
        (
            &MARKDOWN_MODE,
            "table.md",
            "| Name | Route | Note |\n| :--- | ---: | :---: |\n| Alice | [A long route through the valley toward the mountain](https://example.com) | |\n| Bob | South | Ready |\n",
        ),
    ] {
        for width in [100, 54] {
            let doc = OutlineDocument::from_source(mode, text, Path::new(name));
            let mut view = App::from_document(&doc, Path::new(name), width, 30);
            for visible in [false, true] {
                assert_eq!(
                    all(&mut view, visible),
                    "Name\tRoute\tNote\nAlice\tA long route through the valley toward the mountain\t\nBob\tSouth\tReady\n",
                    "{name} width {width}"
                );
            }
        }
    }
}

#[test]
fn table_copy_preserves_leading_middle_and_empty_rows_when_clipped() {
    let text = "| A | B | C | D | E | F | G | H | I | J | K | L | M | N |\n| | Middle | | | | | | | | | | | | End |\n| | | | | | | | | | | | | | |\n";
    for width in [100, 54] {
        let mut view = App::new(text, Path::new("wide.org"), width, 30);
        for visible in [false, true] {
            assert_eq!(
                all(&mut view, visible),
                "A\tB\tC\tD\tE\tF\tG\tH\tI\tJ\tK\tL\tM\tN\n\tMiddle\t\t\t\t\t\t\t\t\t\t\t\tEnd\n\t\t\t\t\t\t\t\t\t\t\t\t\t\n"
            );
        }
    }
}

#[test]
fn table_copy_partial_cells_and_adjacent_literal_borders() {
    let text = "| Name | Route | Note |\n|------+-------+------|\n| Alice | Valley | |\n| Bob | South | Ready |\n\n#+begin_example\n│ literal │ border │\n| not | a table |\n#+end_example\n";
    for width in [100, 54] {
        let mut view = App::new(text, Path::new("table.org"), width, 30);
        for visible in [false, true] {
            let start = text.find("Alice").unwrap() + 1;
            let end = text.find("Valley").unwrap() + 3;
            assert_eq!(
                view.command_region_text(start..end, visible).unwrap(),
                "lice\tVal"
            );
            let copied = all(&mut view, visible);
            assert!(
                copied.contains("│ literal │ border │\n| not | a table |"),
                "{copied:?}"
            );
        }
    }
}

#[test]
fn multiline_items_copy_as_one_paragraph_in_org_and_markdown() {
    let text = "- Parent item starts here\n  and continues on a second line.\n- Next\n";
    for (mode, name) in [(&ORG_MODE, "list.org"), (&MARKDOWN_MODE, "list.md")] {
        for width in [100, 54] {
            let document = OutlineDocument::from_source(mode, text, Path::new(name));
            let mut view = App::from_document(&document, Path::new(name), width, 30);
            let source = view.command_source().unwrap().0;
            let partial = source.find("starts here").unwrap()..source.find("second").unwrap();
            for visible in [false, true] {
                assert_eq!(
                    all(&mut view, visible),
                    "– Parent item starts here and continues on a second line.\n– Next\n",
                    "{name}, width {width}, visible {visible}"
                );
                assert_eq!(
                    view.command_region_text(partial.clone(), visible).unwrap(),
                    "starts here and continues on a ",
                    "{name}, width {width}, visible {visible}"
                );
            }
        }
    }
}

#[test]
fn oversized_list_context_names_the_list_limit_without_a_fold() {
    let text = format!("- Parent\n{}- Next\n", "  continued words.\n".repeat(4000));
    let mut view = App::new(&text, Path::new("list.org"), 100, 30);
    let start = text.rfind("continued").unwrap();
    for visible in [false, true] {
        assert_eq!(
            view.command_region_text(start..start + 9, visible)
                .unwrap_err(),
            "Not copied: list context exceeds the synchronous render limit"
        );
    }
}

#[test]
#[ignore = "One debug copy timing per review fixture, run explicitly"]
fn region_copy_review_timing() {
    for (mode, name, text) in [
        (
            &MARKDOWN_MODE,
            "items.md",
            (0..3000)
                .map(|i| format!("- item {i:04}\n"))
                .collect::<String>(),
        ),
        (
            &ORG_MODE,
            "paragraphs.org",
            (0..3000)
                .map(|i| format!("p{i:04}\n\n"))
                .collect::<String>(),
        ),
    ] {
        let document = OutlineDocument::from_source(mode, &text, Path::new(name));
        let mut view = App::from_document(&document, Path::new(name), 100, 30);
        let start = Instant::now();
        let copied = all(&mut view, false);
        let elapsed = start.elapsed();
        assert!(copied.contains("2999"));
        println!(
            "{name}: {:.3} ms (one debug sample, copy only)",
            elapsed.as_secs_f64() * 1000.0
        );
    }
}

#[test]
fn list_copy_keeps_physical_continuation_context() {
    let text = "- Parent\n  - Child starts here\n    and continues with *warm boots* for the valley walk.\n    - Grandchild\n";
    for width in [100, 54] {
        let mut view = App::new(text, Path::new("list.org"), width, 30);
        let start = text.find("and continues").unwrap();
        let end = text.find("    - Grandchild").unwrap();
        for visible in [false, true] {
            assert_eq!(
                view.command_region_text(start..end, visible).unwrap(),
                "and continues with warm boots for the valley walk.\n"
            );
        }
    }
}

#[test]
fn table_copy_retains_ancestor_fold_and_drawer_policy() {
    let text = "* Trip\n- Supplies\n  | Name | Route |\n  |------+-------|\n  | Alice | Valley |\n:LOGBOOK:\n| Hidden | Drawer |\n:END:\n* COMMENT Private\n| Secret | Table |\n* Work\nReady.\n";
    for width in [100, 54] {
        let mut view = App::new(text, Path::new("fold.org"), width, 30);
        let item = text.find("- Supplies").unwrap();
        view.folded.set(item, Some(Fold::Subtree));
        view.reflow(width, 30);
        let start = text.find("Alice").unwrap();
        for visible in [false, true] {
            assert_eq!(
                view.command_region_text(start..start + 5, visible).unwrap(),
                if visible { "" } else { "Alice" }
            );
            let copied = all(&mut view, visible);
            assert!(!copied.contains("Hidden"), "{copied:?}");
            assert!(!copied.contains("Secret"), "{copied:?}");
        }
    }
}

#[test]
fn table_copy_checks_whole_intersecting_block_before_rendering() {
    let text = format!("| Name | Route |\n{}", "| Alice | Valley |\n".repeat(4000));
    let mut view = App::new(&text, Path::new("large.org"), 100, 30);
    let start = text.find("Alice").unwrap();
    assert!(
        view.command_region_text(start..start + 5, false)
            .unwrap_err()
            .contains("synchronous render limit")
    );
}

#[test]
fn clipboard_success_deactivates_and_refusal_or_failed_write_does_not() {
    let fixture = Fixture::new("region-clipboard");
    fs::write(fixture.path("a.org"), "* Packing\nBring *boots*.\n").unwrap();
    let mut runtime = session(&fixture, 54);
    let mut output = Vec::new();
    run(&mut runtime, &mut output, false);
    assert!(output.is_empty());
    let view = runtime.navigation.selected_view_mut();
    mark_state::run(view, Command::MarkWholeBuffer, false);
    run(&mut runtime, &mut output, false);
    assert_eq!(
        output,
        clipboard_sequence("●Packing\nBring boots.\n").unwrap()
    );
    assert!(
        !runtime
            .navigation
            .selected_view()
            .region_marks()
            .unwrap()
            .active()
    );
    mark_state::run(
        runtime.navigation.selected_view_mut(),
        Command::MarkWholeBuffer,
        false,
    );
    struct Broken;
    impl io::Write for Broken {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::Error::other("test failure"))
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    run(&mut runtime, &mut Broken, false);
    assert!(
        runtime
            .navigation
            .selected_view()
            .region_marks()
            .unwrap()
            .active()
    );
    assert!(
        runtime
            .navigation
            .selected_view()
            .echo_message()
            .unwrap()
            .0
            .starts_with("Copy failed:")
    );
}

#[test]
fn source_tabs_crlf_and_controls_use_the_existing_literal_projection() {
    let fixture = Fixture::new("region-source");
    let path = fixture.path("packing.rs");
    for (text, expected, fold) in [
        (
            "fn main() {\r\n\tlet boots = \"λ\";\r\n}\r\n",
            "fn main() {\n    let boots = \"λ\";\n}\n",
            true,
        ),
        ("\r\n", "\n", false),
    ] {
        fs::write(&path, text).unwrap();
        for width in [100, 54] {
            let link = FileLink {
                path: path.clone(),
                revision: None,
                line: Some(1),
                search: None,
                column: None,
            };
            let mut view = SourceView::open(&link, width, 30).unwrap();
            assert_eq!(all(&mut view, false), expected);
            if fold {
                view.wait_for_outline();
                view.set_fold_for_test(0, true);
                let folds = view.folded.clone();
                assert!(!folds.is_empty());
                assert_eq!(all(&mut view, false), expected);
                assert!(!all(&mut view, true).contains("boots"));
                assert_eq!(view.folded, folds);
            }
        }
    }
}

#[test]
fn clipboard_size_boundary_and_fold_slice_refusal_keep_the_region() {
    let fixture = Fixture::new("region-limit");
    let fits = "a".repeat(TEXT_LIMIT);
    for (text, sent) in [(fits.clone(), true), (format!("{fits}b"), false)] {
        fs::write(fixture.path("a.org"), &text).unwrap();
        let mut runtime = session(&fixture, 54);
        mark_state::run(
            runtime.navigation.selected_view_mut(),
            Command::MarkWholeBuffer,
            false,
        );
        let mut output = Vec::new();
        run(&mut runtime, &mut output, false);
        assert_eq!(!output.is_empty(), sent);
        assert_eq!(
            runtime
                .navigation
                .selected_view()
                .region_marks()
                .unwrap()
                .active(),
            !sent
        );
    }
    let text = format!("* Packing\n{}\n", "boots ".repeat(12000));
    let mut view = App::new(&text, Path::new("large.org"), 54, 30);
    view.folded.set(0, Some(Fold::Subtree));
    view.reflow(54, 30);
    assert!(all(&mut view, true).contains("Packing"));
    let range = view.command_accessible_range().unwrap();
    assert!(
        view.command_region_text(range, false)
            .unwrap_err()
            .contains("synchronous render limit")
    );
}

#[test]
fn narrowed_org_clamps_in_one_echo_and_reversed_region_copies_the_same_text() {
    let fixture = Fixture::new("region-clamp");
    let text = "* Before\nSecret first.\n* Packing\nBring boots.\n* After\nSecret last.\n";
    fs::write(fixture.path("a.org"), text).unwrap();
    let mut runtime = session(&fixture, 54);
    let view = runtime.navigation.selected_view_mut();
    mark_state::run(view, Command::MarkWholeBuffer, false);
    runtime
        .navigation
        .app
        .select_heading(text.find("* Packing").unwrap());
    runtime.navigation.app.zoom_content().unwrap();
    let mut output = Vec::new();
    run(&mut runtime, &mut output, false);
    assert_eq!(
        output,
        clipboard_sequence("●Packing\nBring boots.\n").unwrap()
    );
    let echo = runtime.navigation.selected_view().echo_message().unwrap().0;
    assert!(
        echo.starts_with("Copied:") && echo.contains("(clamped to the narrowed region)"),
        "{echo}"
    );
    let view = runtime.navigation.selected_view_mut();
    mark_state::run(view, Command::MarkWholeBuffer, false);
    mark_state::run(view, Command::ExchangePointAndMark, false);
    output.clear();
    run(&mut runtime, &mut output, true);
    assert_eq!(
        output,
        clipboard_sequence("●Packing\nBring boots.\n").unwrap()
    );
}

#[test]
fn source_control_substitutions_are_copied_without_raw_terminal_controls() {
    let fixture = Fixture::new("region-control");
    let path = fixture.path("control.rs");
    fs::write(&path, "// text \x1b[31mred\x07 end\nfn main() {}\n").unwrap();
    let link = FileLink {
        path,
        revision: None,
        line: Some(1),
        search: None,
        column: None,
    };
    let mut view = SourceView::open(&link, 54, 30).unwrap();
    let copied = all(&mut view, false);
    assert!(copied.contains("red"));
    assert!(!copied.chars().any(|ch| ch.is_control() && ch != '\n'));
}

#[test]
fn body_and_children_folds_use_the_same_full_and_visible_copy_policies() {
    let text = "* Packing\nOwn body.\n** Clothing\nChild boots.\n* Work\nReview notes.\n";
    for fold in [Fold::Body, Fold::Children] {
        let mut view = App::new(text, Path::new("packing.org"), 54, 30);
        view.folded.set(0, Some(fold));
        view.reflow(54, 30);
        let visible = all(&mut view, true);
        let full = all(&mut view, false);
        assert!(
            full.contains("Own body.") && full.contains("Child boots."),
            "{full:?}"
        );
        assert!(
            !visible.contains(if fold == Fold::Body {
                "Own body."
            } else {
                "Child boots."
            }),
            "{visible:?}"
        );
    }
}

#[test]
fn a_partial_folded_code_block_keeps_its_literal_rendering_context() {
    let text = "* Packing\n#+begin_src rust\nlet note = \"*literal stars*\";\n#+end_src\n* Work\nReview.\n";
    let mut view = App::new(text, Path::new("literal.org"), 54, 30);
    view.folded
        .set(text.find("#+begin_src").unwrap(), Some(Fold::Block));
    view.reflow(54, 30);
    let start = text.find("*literal").unwrap();
    let end = start + "*literal stars*".len();
    assert_eq!(
        view.command_region_text(start..end, false).unwrap(),
        "*literal stars*"
    );
    assert_eq!(view.command_region_text(start..end, true).unwrap(), "");
}

#[test]
fn partial_copy_refuses_an_oversized_folded_block_context() {
    let text = format!(
        "* Packing\n#+begin_src rust\nlet note = \"*literal stars*\";\n{}#+end_src\n",
        "let boots = true;\n".repeat(20000)
    );
    let mut view = App::new(&text, Path::new("large-block.org"), 54, 30);
    view.folded
        .set(text.find("#+begin_src").unwrap(), Some(Fold::Block));
    view.reflow(54, 30);
    let start = text.find("*literal").unwrap();
    let end = start + "*literal stars*".len();
    assert!(
        view.command_region_text(start..end, false)
            .unwrap_err()
            .contains("synchronous render limit")
    );
}
