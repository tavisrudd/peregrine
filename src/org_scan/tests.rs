// Per-thread test instrumentation only; no production state or communication.
thread_local! {
    pub(super) static SOURCE_BYTES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(crate) fn source_bytes_during<T>(run: impl FnOnce() -> T) -> (T, usize) {
    SOURCE_BYTES.with(|count| count.set(0));
    let result = run();
    (result, SOURCE_BYTES.with(std::cell::Cell::get))
}

use super::{
    Heading, LineKind, ListItem, element_at, entry_shows_text, fold_hides, heading_main_part,
    id_source_section, is_comment_title, lines, list_items, startup_visibility,
};
use crate::folds::Fold;
use pere_core::mode::Element;

fn kinds(source: &str) -> Vec<LineKind<'_>> {
    lines(source).map(|line| line.kind).collect()
}

#[test]
fn comment_title_marker_is_exact_and_case_sensitive() {
    for title in ["COMMENT", "COMMENT label", "COMMENT  spaced label"] {
        assert!(is_comment_title(title), "{title}");
    }
    for title in [
        "",
        "COMMENTARY",
        "comment",
        "Comment label",
        "COMMENT\tlabel",
    ] {
        assert!(!is_comment_title(title), "{title}");
    }
}

#[test]
fn property_sections_preserve_file_nodes_and_unicode_subtree_boundaries() {
    let source = ":PROPERTIES:\n:id: file-node\n:END:\n* Café\n:PROPERTIES:\n:CUSTOM_ID: café\n:END:\nBody.\n** Child\nText.\n* After\n";
    assert_eq!(
        id_source_section(source, "file-node").unwrap(),
        Some(source)
    );
    assert_eq!(
        super::property_source_section(source, "custom_id", "café").unwrap(),
        Some("* Café\n:PROPERTIES:\n:CUSTOM_ID: café\n:END:\nBody.\n** Child\nText.\n")
    );
    let duplicate = format!("{source}:PROPERTIES:\n:ID: file-node\n:END:\n");
    assert_eq!(
        super::org_id_in_file(&duplicate, "file-node")
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::InvalidInput
    );
}

#[test]
fn fast_id_lookup_uses_properties_and_rejects_duplicate_ids() {
    let source = "* Literal\n#+begin_src org\n:PROPERTIES:\n:ID: org:wanted\n:END:\n#+end_src  \n* Real\n:PROPERTIES:\n:ID: org:wanted\n:END:  \nBody.\n* Later\nOther.\n";
    let section = id_source_section(source, "org:wanted").unwrap().unwrap();
    assert_eq!(
        section,
        "* Real\n:PROPERTIES:\n:ID: org:wanted\n:END:  \nBody.\n"
    );
    assert!(id_source_section(source, "org:missing").unwrap().is_none());
    let duplicate = format!("{source}* Duplicate\n:PROPERTIES:\n:ID: org:wanted\n:END:\n");
    assert!(
        id_source_section(&duplicate, "org:wanted")
            .unwrap_err()
            .to_string()
            .contains("more than once")
    );
}

#[test]
fn blocks_close_only_on_their_own_end_line() {
    let source = "#+begin_src org\n#+end_example\n* Not a heading?\n#+END_SRC  \n";
    // The heading line ends the unterminated-looking block first, so
    // the begin line is text; a matching end must come before it.
    assert_eq!(
        kinds(source),
        [
            LineKind::Text,
            LineKind::Text,
            LineKind::Heading(Heading {
                level: 1,
                keyword: None,
                title: "Not a heading?"
            }),
            LineKind::Text,
        ]
    );
    let source = "#+begin_src sh\n#+end_example\n#+END_SRC  \nafter\n";
    assert_eq!(
        kinds(source),
        [
            LineKind::BlockBegin { kind: "src" },
            LineKind::BlockLine { kind: "src" },
            LineKind::BlockEnd { kind: "src" },
            LineKind::Text,
        ]
    );
}

#[test]
fn blocks_match_their_kind_not_the_language() {
    let source = "#+begin_src sh\necho\n#+end_src\n";
    assert_eq!(
        kinds(source),
        [
            LineKind::BlockBegin { kind: "src" },
            LineKind::BlockLine { kind: "src" },
            LineKind::BlockEnd { kind: "src" },
        ]
    );
}

#[test]
fn drawers_end_with_trailing_blanks_and_hold_properties() {
    let source = ":PROPERTIES:\n:ID:  file-id \n:END:  \n* Next\n";
    assert_eq!(
        kinds(source)[..3],
        [
            LineKind::DrawerBegin,
            LineKind::Property {
                key: "ID",
                value: "file-id"
            },
            LineKind::DrawerEnd,
        ]
    );
}

/// Each heading's title and fold, in document order, and whether
/// drawers start open.
fn startup(source: &str) -> (Vec<(&str, Option<Fold>)>, bool) {
    let visibility = startup_visibility(source);
    let headings = lines(source)
        .filter_map(|line| match line.kind {
            LineKind::Heading(heading) => Some((heading.title, visibility.folds.get(line.offset))),
            _ => None,
        })
        .collect();
    (headings, visibility.show_drawers)
}

const LEVELS: &str = "* A\n** B\n*** C\n**** D\n***** E\n****** F\n* G\n";

#[test]
fn startup_keyword_sets_the_files_folds() {
    const S: Option<Fold> = Some(Fold::Subtree);
    const B: Option<Fold> = Some(Fold::Body);
    let titles = ["A", "B", "C", "D", "E", "F", "G"];
    let case = |keyword: &str, folds: [Option<Fold>; 7], drawers: bool| {
        let source = format!("#+STARTUP: {keyword}\n{LEVELS}");
        let expected: Vec<_> = titles.into_iter().zip(folds).collect();
        assert_eq!(startup(&source), (expected, drawers), "{keyword}");
    };
    case("overview", [S, S, S, S, S, S, S], false);
    case("fold", [S, S, S, S, S, S, S], false);
    case("content", [B, B, B, B, B, B, B], false);
    case("show2levels", [B, S, S, S, S, S, B], false);
    case("show3levels", [B, B, S, S, S, S, B], false);
    case("show4levels", [B, B, B, S, S, S, B], false);
    case("SHOW5LEVELS", [B, B, B, B, S, S, B], false);
    case("showall", [None; 7], false);
    case("nofold", [None; 7], false);
    case("showeverything", [None; 7], true);
    // The last visibility word wins; other words are ignored.
    case("overview indent content", [B; 7], false);
    case("showeverything overview", [S; 7], false);
    // No word, or a keyword after the first heading: nothing folded.
    assert_eq!(startup(LEVELS).0, titles.map(|title| (title, None)));
    assert_eq!(startup("* A\n#+STARTUP: overview\n").0, [("A", None)]);
}

#[test]
fn visibility_property_sets_a_headings_folds() {
    let drawer = |value: &str| format!(":PROPERTIES:\n:VISIBILITY: {value}\n:END:\n");
    let source = format!(
        "* Folded\n{}body\n** F1\n* Children\n{}body\n** C1\n*** C2\n\
             * Content\n{}body\n** N1\n*** N2\n* All\n{}** A1\n*** A2\n* Plain\n",
        drawer("folded"),
        drawer("children"),
        drawer("content"),
        drawer("all"),
    );
    const S: Option<Fold> = Some(Fold::Subtree);
    const B: Option<Fold> = Some(Fold::Body);
    let expected = |plain: Option<Fold>, below_all: Option<Fold>| {
        vec![
            ("Folded", S),
            ("F1", plain),
            ("Children", None),
            ("C1", S),
            ("C2", S),
            ("Content", B),
            ("N1", B),
            ("N2", B),
            ("All", None),
            ("A1", below_all),
            ("A2", below_all),
            ("Plain", plain),
        ]
    };
    assert_eq!(startup(&source), (expected(None, None), false));
    // Properties apply over the file's word, except `showeverything`.
    assert_eq!(
        startup(&format!("#+STARTUP: overview\n{source}")),
        (expected(S, None), false)
    );
    let everything = format!("#+STARTUP: showeverything\n{source}");
    let (headings, drawers) = startup(&everything);
    assert!(drawers);
    assert!(headings.iter().all(|(_, fold)| fold.is_none()));
    // A nested property applies after its parent's.
    let nested = format!("* P\n{}** Q\n{}*** R\n", drawer("folded"), drawer("all"));
    assert_eq!(
        startup(&format!("#+STARTUP: content\n{nested}")).0,
        [("P", S), ("Q", None), ("R", None)]
    );
}

#[test]
fn a_property_drawer_must_follow_its_heading() {
    // Directly after the heading, or after its planning line.
    let source = "* A\nSCHEDULED: <2026-09-29>\n:PROPERTIES:\n:VISIBILITY: folded\n:END:\n\
                      * B\nbody first\n:PROPERTIES:\n:VISIBILITY: folded\n:END:\n\
                      * C\n\n:PROPERTIES:\n:VISIBILITY: folded\n:END:\n";
    assert_eq!(
        startup(source).0,
        [("A", Some(Fold::Subtree)), ("B", None), ("C", None)]
    );
    let kinds: Vec<_> = lines(source).map(|line| line.kind).collect();
    assert_eq!(kinds[2], LineKind::DrawerBegin);
    assert_eq!(kinds[7], LineKind::GenericDrawerBegin);
    assert_eq!(kinds[8], LineKind::GenericDrawerLine);
    // Before the first heading, the file's drawer may follow keywords.
    let file = "#+title: T\n:PROPERTIES:\n:ID: x\n:END:\n* A\n";
    assert_eq!(
        lines(file).nth(2).map(|line| line.kind),
        Some(LineKind::Property {
            key: "ID",
            value: "x"
        })
    );
}

#[test]
fn heading_text_drops_cookies_and_extra_spaces_only() {
    assert_eq!(
        super::normalize_heading("  A [1/2]\tb [%] [33%] c[] "),
        "A b c[]"
    );
    assert_eq!(super::normalize_heading("x [1/ y"), "x [1/ y");
    assert_eq!(super::normalize_heading("[/]"), "");
    assert_eq!(super::normalize_heading("a\u{1b}b"), "a b");
}

#[test]
fn headings_split_keyword_priority_and_tags_like_the_renderer() {
    let source =
        "#+TODO: NEXT | DONE\n** NEXT [#A] Plan [[id:x][the link]] :work:urgent:\n* TODO\n";
    let headings: Vec<_> = lines(source)
        .filter_map(|line| match line.kind {
            LineKind::Heading(heading) => Some(heading),
            _ => None,
        })
        .collect();
    assert_eq!(
        headings,
        [
            Heading {
                level: 2,
                keyword: Some("NEXT"),
                title: "Plan [[id:x][the link]]"
            },
            Heading {
                level: 1,
                keyword: Some("TODO"),
                title: ""
            },
        ]
    );
}

#[test]
fn element_at_names_the_element_of_each_line() {
    let section = "* Top\n:PROPERTIES:\n:ID: x\n:END:\ntext\n- item\n  more\n  - sub\n\
                       #+begin_src sh\necho\n#+end_src\n:LOGBOOK:\n- note\n:END:\n\
                       | a | b |\n#+begin_unclosed\n";
    let at = |needle: &str| {
        let line = section.find(needle).unwrap();
        element_at(section, line)
    };
    assert_eq!(at("* Top"), Element::Heading);
    assert_eq!(at(":PROPERTIES:"), Element::Drawer);
    assert_eq!(at(":ID:"), Element::Text);
    assert_eq!(at("text"), Element::Text);
    assert_eq!(at("- item"), Element::Item);
    assert_eq!(at("  more"), Element::Text);
    assert_eq!(at("  - sub"), Element::Item);
    // A block is its `#+begin_` line; `org-cycle` folds it there.
    assert_eq!(at("#+begin_src"), Element::Block);
    for line in ["echo", "#+end_src"] {
        assert_eq!(at(line), Element::Text, "{line}");
    }
    assert_eq!(at(":LOGBOOK:"), Element::Drawer);
    // A table is text: its fields are read-only here.
    assert_eq!(at("| a"), Element::Text);
    // A block with no end is text.
    assert_eq!(at("#+begin_unclosed"), Element::Text);
}

#[test]
fn fold_hides_the_rest_of_a_block_drawer_or_item() {
    let text = "* Top\n:PROPERTIES:\n:ID: x\n:END:\n- item\n  more\n\
                    #+begin_src sh\n:END:\necho\n#+end_src\nafter\n\
                    :LOGBOOK:\n#+begin_example\n#+end_example\n- note\n:END:\n\
                    :OPEN:\n* Next\n:END:\n";
    let at = |needle: &str| text.find(needle).unwrap();
    let through = |needle: &str| at(needle) + needle.len() + 1;
    let hides = |needle: &str, fold| fold_hides(text, at(needle), fold);
    assert_eq!(
        hides(":PROPERTIES:", Fold::Drawer),
        Some(at(":ID:")..at("- item"))
    );
    // A block hides through its end line; an `:END:` inside it is text.
    assert_eq!(
        hides("#+begin_src", Fold::Block),
        Some(at(":END:\necho")..through("#+end_src"))
    );
    // A drawer ends at its own `:END:`, past a block's end line.
    assert_eq!(
        hides(":LOGBOOK:", Fold::Drawer),
        Some(at("#+begin_example")..at(":OPEN:"))
    );
    assert_eq!(
        hides("- item", Fold::Subtree),
        Some(at("  more")..at("#+begin_src"))
    );
    // A drawer whose `:END:` is past the next heading does not close,
    // a fold of the wrong kind hides nothing, and neither does a
    // heading's fold, which the parse hides.
    assert_eq!(hides(":OPEN:", Fold::Drawer), None);
    assert_eq!(hides("#+begin_src", Fold::Drawer), None);
    assert_eq!(hides(":LOGBOOK:", Fold::Block), None);
    assert_eq!(hides("* Top", Fold::Subtree), None);
    // Not at a line start.
    assert_eq!(fold_hides(text, at(":PROPERTIES:") + 1, Fold::Drawer), None);
}

#[test]
fn list_items_follow_orgs_list_rules() {
    let text = "- a\n  a text\n  - b\n    #+begin_src sh\necho\n    #+end_src\n\n\
                    \x20 - c\n\n  after c\n- d\n";
    let at = |needle: &str| text.find(needle).unwrap();
    let items = list_items(text, 0);
    let offsets: Vec<(usize, usize, bool)> = items
        .iter()
        .map(|item| (item.offset, item.depth, item.body))
        .collect();
    // `- a` has text of its own before and after its sub-items; `- b`
    // holds a block whose lines sit at column 0; `- c` is one line.
    assert_eq!(
        offsets,
        [
            (0, 1, true),
            (at("  - b"), 2, true),
            (at("  - c"), 2, false)
        ]
    );
    // Each ends before the blank lines after it; `- a` at `- d`.
    let end_of = |needle: &str| at(needle) + needle.len() + 1;
    assert_eq!(items[0].end, end_of("  after c"));
    assert_eq!(items[1].end, end_of("    #+end_src"));
    assert_eq!(items[2].end, end_of("  - c"));
    assert_eq!(items[0].hidden(text), at("  a text")..end_of("  after c"));
    assert!(items[2].hidden(text).is_empty());
    // A heading or two blank lines end the list.
    let ends = |text: &str| list_items(text, 0)[0].end;
    assert_eq!(ends("- a\n  more\n* H\n  more\n"), 11);
    assert_eq!(ends("- a\n\n\n  more\n"), 4);
    // Not an item: a paragraph, a heading, the middle of a line.
    assert_eq!(list_items("text\n- a\n", 0), Vec::<ListItem>::new());
    assert!(list_items("* H\n", 0).is_empty());
    assert!(list_items("- a\n", 1).is_empty());
    assert!(list_items("- a\n", 9).is_empty());
}

#[test]
fn list_item_tabs_use_display_columns() {
    let source = "- parent\n  - child\n\tchild continuation\n\t- nested\n\t  nested continuation\n- sibling\n";
    let items = list_items(source, 0);
    assert_eq!(items.len(), 3);
    assert_eq!(items[1].depth, 2);
    assert_eq!(items[2].depth, 3);
    assert!(items[1].body);
    assert_eq!(items[1].end, source.find("- sibling").unwrap());
    assert_eq!(super::list_item_indent("\t- nested"), Some(1));
}

#[test]
fn canonical_items_agree_with_rendered_generic_drawer_structure() {
    let section = crate::test_fixtures::GENERIC_DRAWER_ITEMS;
    let outer = section.find("- outer").unwrap();
    let inner = section.find("  - inner").unwrap();
    let after = section.find("    - after").unwrap();
    // A misplaced property-looking opener is a generic drawer, never a
    // second list grammar whose interpretation depends on the selected item.
    assert_eq!(element_at(section, inner), Element::Text);
    assert_eq!(element_at(section, after), Element::Item);
    let entries = |start| {
        list_items(section, start)
            .into_iter()
            .map(|item| (item.offset, item.depth))
            .collect::<Vec<_>>()
    };
    assert_eq!(entries(outer), [(outer, 1), (after, 2)]);
    assert!(entries(inner).is_empty());
    let mut facts = super::FoldFacts::default();
    for line in super::structure(section) {
        facts.push(line);
    }
    facts.finish();
    let canonical: Vec<_> = facts
        .items(outer)
        .iter()
        .map(|item| (item.offset, item.depth))
        .collect();
    assert_eq!(canonical, entries(outer));
    assert!(facts.items(inner).is_empty());

    // The reference structure treats the misplaced property-looking opener
    // as a generic drawer; the rendered document hides its inner item.
    let structure = crate::render::visible_source(section, &crate::folds::Folds::new(), false);
    assert_eq!(facts.drawers.len(), structure.drawers.len());
    assert_eq!(
        facts.drawers[0],
        structure.drawers[0].start..structure.drawers[0].end
    );
    assert!(
        structure
            .drawers
            .iter()
            .any(|drawer| drawer.start < inner && inner < drawer.end && drawer.end <= after)
    );
    let rendered =
        crate::render::render_view(section, 100, false, &crate::folds::Folds::new(), false);
    let plain = pere_text::strip_ansi(&rendered.text);
    assert!(
        plain.contains("outer") && plain.contains("after"),
        "{plain}"
    );
    assert!(
        !plain.contains("inner") && !plain.contains("more"),
        "{plain}"
    );
}

#[test]
fn entry_shows_text_skips_blank_lines_keywords_and_hidden_drawers() {
    let drawer = "* A\n:PROPERTIES:\n:ID: x\n:END:\n\n";
    assert!(!entry_shows_text(drawer, false));
    assert!(entry_shows_text(drawer, true));
    let logbook = "* A\n:LOGBOOK:\n- note\n:END:\n#+caption: c\n";
    assert!(!entry_shows_text(logbook, false));
    assert!(entry_shows_text(logbook, true));
    assert!(entry_shows_text("* A\n:PROPERTIES:\n:END:\nbody\n", false));
    assert!(entry_shows_text("* A\n#+results:\n: 1\n", false));
    assert!(!entry_shows_text("* A\n#+caption: metadata\n", false));
    assert!(entry_shows_text("* A\n#+caption: metadata\n", true));
    assert!(!entry_shows_text("* A\n", false));
    assert!(!entry_shows_text("* A", false));
}

#[test]
fn heading_main_part_splits_at_the_first_top_level_separator() {
    fn main(title: &str) -> Option<&str> {
        heading_main_part(title, |_| false, &mut || Ok(()))
            .unwrap()
            .map(|len| &title[..len])
    }
    for (title, expected) in [
        ("Alpha :: beta gamma", Some("Alpha")),
        ("Alpha   ::  beta", Some("Alpha")),
        ("Alpha\t::\tbeta", Some("Alpha")),
        ("Alpha ::", Some("Alpha")),
        ("A :: b :: c", Some("A")),
        ("main part :: sub [[file:x::y][link]]", Some("main part")),
        // No separator: `::` needs space or a title edge on both sides.
        ("Rust std::fs notes", None),
        ("Alpha ::beta", None),
        ("Alpha:: beta", None),
        ("Plain", None),
        ("", None),
        // An empty main part keeps the whole title.
        (":: notes", None),
        ("   :: notes", None),
        // Links and verbatim or code spans do not split.
        ("[[file:x :: y]] rest", None),
        (
            "[[file:x :: y][x :: y]] :: tail",
            Some("[[file:x :: y][x :: y]]"),
        ),
        ("=a :: b= after", None),
        ("~a :: b~ :: tail", Some("~a :: b~")),
        ("x =a :: b= :: tail", Some("x =a :: b=")),
        // An unclosed span is plain text.
        ("=open :: tail", Some("=open")),
        ("[[open :: tail", Some("[[open")),
        ("é :: ü", Some("é")),
    ] {
        assert_eq!(main(title), expected, "{title:?}");
    }
    // A separator inside a span the caller reports as literal stays.
    let title = "a :: b :: c";
    let literal = |range: std::ops::Range<usize>| range.start == 2;
    assert_eq!(
        heading_main_part(title, literal, &mut || Ok(())).unwrap(),
        Some("a :: b".len())
    );
}

#[test]
fn prepared_fold_facts_match_scanner_queries_at_every_line_start() {
    for source in [
        "* H\n:PROPERTIES:\n:ID: x\n:END:\n#+caption: c\n** Child\nbody\n",
        "preamble\n* H\n- root\n  text\n  - sub\n    #+begin_src sh\nunindented\n    #+end_src\n\n\n  - next\n",
        "* H\n:LOGBOOK:\n:INNER:\n- hidden\n:END:\n:OPEN:\ntext\n* Next\n:END:\n",
        "* H\r\n- item\r\n  body\r\n  - child\r\n\r\n  tail",
        "* H\n:LOGBOOK:\n#+begin_example\n:END:\n#+end_example\n- shown\n",
    ] {
        let mut facts = super::FoldFacts::default();
        let scanned: Vec<_> = super::structure(source).buffered_drawers().collect();
        let streaming: Vec<_> = super::structure(source)
            .map(|line| (line.offset, line.kind))
            .collect();
        assert_eq!(
            scanned
                .iter()
                .map(|line| (line.offset, line.kind))
                .collect::<Vec<_>>(),
            streaming
        );
        for line in &scanned {
            facts.push(*line);
        }
        facts.finish();
        for line in &scanned {
            assert_eq!(facts.element(line.offset), element_at(source, line.offset));
            let prepared = facts.items(line.offset);
            let expected = list_items(source, line.offset);
            let depth = prepared.first().map_or(1, |item| item.depth);
            let normalized: Vec<_> = prepared
                .iter()
                .map(|item| ListItem {
                    depth: item.depth - depth + 1,
                    ..*item
                })
                .collect();
            assert_eq!(normalized, expected, "{source:?} at {}", line.offset);
            if matches!(line.kind, LineKind::Heading(_)) {
                let end = scanned
                    .iter()
                    .find(|next| {
                        next.offset > line.offset && matches!(next.kind, LineKind::Heading(_))
                    })
                    .map_or(source.len(), |next| next.offset);
                for shown in [false, true] {
                    assert_eq!(
                        facts.body(line.offset, shown),
                        entry_shows_text(&source[line.offset..end], shown)
                    );
                }
            }
        }
    }
}

#[test]
fn incremental_item_reducer_exposes_open_state_and_reuses_storage() {
    let source = "- parent\n  - child\n  continuation\n- sibling\n";
    let mut arena = super::ListItemArena::default();
    let mut lines = super::structure(source);
    for _ in 0..2 {
        arena
            .push::<true>(lines.next().unwrap(), &mut || Ok(()))
            .unwrap();
    }
    let (items, open, _) = arena.state();
    assert_eq!(
        open.iter()
            .map(|(index, _)| items[*index].offset)
            .collect::<Vec<_>>(),
        vec![0, 9]
    );
    for line in lines {
        arena.push::<true>(line, &mut || Ok(())).unwrap();
    }
    let (items, open, _) = arena.state();
    assert_eq!(items[0].end, source.find("- sibling").unwrap());
    assert_eq!(open.len(), 1);
    arena.reset();
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for line in super::structure(source) {
            arena.push::<true>(line, &mut || Ok(())).unwrap();
        }
    });
    assert_eq!(allocations, 0);
}
