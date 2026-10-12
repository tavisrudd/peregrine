//! Scanner and renderer agreement, metadata, IDs and section targets.

use crate::navigation_target::{InitialTarget, JumpTarget};
use crate::tui::{print_tree, print_zoomed_contents, App};
use std::path::Path;

#[test]
fn text_scanners_agree_with_the_renderer_on_drawers_blocks_and_titles() {
    let jump = |target| InitialTarget::Jump(target);
    // A drawer whose :END: has trailing blanks still closes.
    let source = "* A\n:PROPERTIES:\n:ID: a\n:END:  \nA body\n* B\nB body\n* C\n";
    let section = crate::tui::zoom_source_section(source, &jump(JumpTarget::Line(7))).unwrap();
    assert_eq!(section, "* B\nB body\n");
    // A file-level drawer (an org-roam file node) names the whole file.
    let roam = ":PROPERTIES:\n:ID: file-node\n:END:\n#+title: Node\n* H\n";
    assert!(crate::tui::org_id_in_file(roam, "file-node").unwrap());
    assert_eq!(
        crate::tui::zoom_source_section(roam, &jump(JumpTarget::Id("file-node".into()))).unwrap(),
        roam
    );
    // <<target>> inside a literal block, or as part of a <<<radio>>>
    // target, is not the target.
    let anchors = "* One\n#+begin_src org\nnot <<t1>> here\n#+end_src\n<<<t1>>> radio\n* Two\nreal <<t1>> target\n";
    assert_eq!(crate::tui::anchor_source_line(anchors, "t1").unwrap(), 7);
    // Heading queries see the title the outline shows: no tags or
    // priority, and the file's own TODO keywords.
    let headings = "#+TODO: NEXT | DONE\n* NEXT [#A] Alpha :tag:\nbody\n* Beta\n";
    assert!(crate::tui::heading_source_section(headings, "tag").is_err());
    assert_eq!(
        crate::tui::heading_source_section(headings, "Alpha NEXT").unwrap(),
        "* NEXT [#A] Alpha :tag:\nbody\n"
    );
}

#[test]
fn heading_jumps_match_custom_todo_keywords_on_both_paths() {
    // `--jump heading:` strips the file's own `#+TODO` and `#+SEQ_TODO`
    // words (fast-access keys and done words included) on the zoom
    // fast path and in the viewer's outline, and both pick one heading.
    let source = "#+TODO: NEXT(n) BLOCKED(b) | FIXED(f)\n#+SEQ_TODO: TRIAGE | WONTFIX\n* Intro\n* NEXT [#A] Write the parser :code:\n** BLOCKED Waiting on review\n* FIXED Crash on empty file\n* TRIAGE Mystery report\n* WONTFIX Old idea\n";
    let mut app = App::new(source, Path::new("custom.org"), 80, 24);
    for (query, line, heading) in [
        (
            "Write the parser",
            4,
            "* NEXT [#A] Write the parser :code:\n",
        ),
        ("parser NEXT", 4, "* NEXT [#A] Write the parser :code:\n"),
        ("** Waiting BLOCKED", 5, "** BLOCKED Waiting on review\n"),
        ("* Crash FIXED", 6, "* FIXED Crash on empty file\n"),
        ("Mystery TRIAGE", 7, "* TRIAGE Mystery report\n"),
        ("* Old WONTFIX", 8, "* WONTFIX Old idea\n"),
    ] {
        let target = InitialTarget::Jump(JumpTarget::Heading(query.to_owned()));
        let section = crate::tui::zoom_source_section(source, &target).unwrap();
        assert!(section.starts_with(heading), "{query}: {section:?}");
        app.apply_initial_target(&target).unwrap();
        assert_eq!(app.view.source_lines[app.cursor], Some(line), "{query}");
    }
    // The keyword is not part of the title, and tags are not matched.
    for query in ["* Waiting", "code"] {
        let target = InitialTarget::Jump(JumpTarget::Heading(query.to_owned()));
        assert!(
            crate::tui::zoom_source_section(source, &target).is_err(),
            "{query}"
        );
        assert!(app.apply_initial_target(&target).is_err(), "{query}");
    }
}

/// The rendered line of each heading, by title.
fn heading_lines(app: &App) -> Vec<(String, String)> {
    let lines: Vec<&str> = app.view.text.lines().collect();
    app.view
        .headings
        .iter()
        .map(|heading| (heading.title.clone(), lines[heading.row].to_owned()))
        .collect()
}

#[test]
fn zoomed_and_large_jump_sections_keep_the_files_todo_keywords() {
    // Keywords declared at the top of a file over the large-file limit
    // reach a section that holds none of their declarations: on the
    // --zoom path, the large-file jump path, after a relayout, in the
    // section's tree and in printed --zoom output.
    let path = Path::new("keywords.org");
    let mut source = String::from(
        "#+TODO: NEXT(n) WAIT | FIXED(f)\n#+SEQ_TODO: OPEN | SHUT\n#+TYP_TODO: BUG CLOSED\n* Intro\n",
    );
    while source.len() <= 70 * 1024 {
        source.push_str("A filler line that keeps the file over the limit.\n");
    }
    source.push_str(
        "* FIXED Crash\nbody\n** NEXT child\n** OPEN seq\n** BUG typed\n*** CLOSED gone\n* WAIT later\n",
    );
    let document =
        crate::document::OutlineDocument::from_source(&crate::mode::ORG_MODE, &source, path);
    let full = App::from_document(&document, path, 80, 24);
    let full_lines = heading_lines(&full);
    let titles = ["Crash", "child", "seq", "typed", "gone"];
    let expected: Vec<_> = full_lines
        .iter()
        .filter(|(title, _)| titles.contains(&title.as_str()))
        .cloned()
        .collect();
    assert_eq!(
        expected
            .iter()
            .map(|(title, _)| title.as_str())
            .collect::<Vec<_>>(),
        titles
    );
    // The done word draws in the done face, unlike the title.
    assert!(
        expected[0].1.contains(crate::tui::faces::ORG_DONE.ansi),
        "{:?}",
        expected[0].1
    );
    let target = InitialTarget::Jump(JumpTarget::Heading("Crash".to_owned()));
    let zoomed = crate::tui::zoom_source_section(&document, &target).unwrap();
    let fast = crate::tui::large_file_section(&document, Some(&target), false)
        .unwrap()
        .unwrap();
    assert_eq!(fast, zoomed);
    assert!(
        crate::tui::large_file_section(&document, Some(&target), true)
            .unwrap()
            .is_none()
    );
    let start = zoomed.as_ptr() as usize - document.as_ptr() as usize;
    let section = document.section(start..start + zoomed.len());
    assert!(!section.contains("#+TODO"));
    let mut app = App::from_document(&section, path, 80, 24);
    assert_eq!(heading_lines(&app), expected);
    app.reflow(54, 24);
    let mut narrow = App::from_document(&document, path, 54, 24);
    narrow.reflow(54, 24);
    let narrow_lines: Vec<_> = heading_lines(&narrow)
        .into_iter()
        .filter(|(title, _)| titles.contains(&title.as_str()))
        .collect();
    assert_eq!(heading_lines(&app), narrow_lines);
    // The tree of the section shows the rows of the whole file's tree.
    let tree_rows = |app: &mut App| {
        app.enter_tree();
        app.tree_cache
            .as_ref()
            .unwrap()
            .lines
            .iter()
            .map(|line| line.to_owned())
            .collect::<Vec<_>>()
    };
    let mut whole = App::from_document(&document, path, 80, 24);
    let whole_rows = tree_rows(&mut whole);
    let mut section_app = App::from_document(&section, path, 80, 24);
    let section_rows = tree_rows(&mut section_app);
    assert_eq!(section_rows.len(), titles.len());
    for row in &section_rows {
        assert!(whole_rows.contains(row), "{row:?} not in {whole_rows:?}");
    }
    assert!(
        section_rows[0].contains(crate::tui::faces::ORG_DONE.ansi),
        "{:?}",
        section_rows[0]
    );
    // Printed --zoom output colours the keywords as the full print does.
    let printed =
        print_zoomed_contents(&document, 80, Some(target), true, Default::default()).unwrap();
    assert_eq!(printed.lines().next().unwrap(), expected[0].1);
}

#[test]
fn a_file_level_id_opens_the_file_at_its_start() {
    let roam = ":PROPERTIES:\n:ID: file-node\n:END:\n#+title: Node\nBody\n* H\ntext\n";
    let mut app = App::new(roam, Path::new("roam.org"), 80, 24);
    app.set_point_row(3);
    app.apply_initial_target(&InitialTarget::Jump(JumpTarget::Id("file-node".into())))
        .unwrap();
    assert_eq!((app.cursor, app.top), (0, 0));
}

#[test]
fn document_line_zoom_selects_the_containing_heading_or_names_the_line() {
    let source = "Intro\n\n* A\nbody a\n** A1\nbody a1\n* B\nbody b\n";
    let line = |line| InitialTarget::Jump(JumpTarget::Line(line));
    let section = |at| crate::tui::zoom_source_section(source, &line(at));
    assert_eq!(section(4).unwrap(), "* A\nbody a\n** A1\nbody a1\n");
    assert_eq!(section(6).unwrap(), "** A1\nbody a1\n");
    assert_eq!(section(8).unwrap(), "* B\nbody b\n");
    let error = section(1).unwrap_err().to_string();
    assert_eq!(error, "line 1 is inside no heading");
    assert!(section(9).is_err());
    // The tree narrows to the same selection; a line before the first
    // heading prints the whole tree only without --zoom.
    let document = crate::document::OutlineDocument::from_source(
        &crate::mode::ORG_MODE,
        source,
        Path::new("x.org"),
    );
    let tree = |at, zoom| {
        print_tree(
            &document,
            80,
            Some(JumpTarget::Line(at)),
            zoom,
            false,
            crate::render::Decorations::Plain,
        )
    };
    assert_eq!(tree(6, true).unwrap(), "** A1\n");
    assert_eq!(tree(1, false).unwrap(), "* A\n** A1\n* B\n");
    assert_eq!(
        tree(1, true).unwrap_err().to_string(),
        "line 1 is inside no heading"
    );
}

#[test]
fn zoom_section_finds_anchor_and_ignores_heading_text_inside_blocks() {
    let source = "* Root\n#+begin_src sh\n,* Fake\n#+end_src\n** Child\n:PROPERTIES:\n:ID: org:child\n:END:\nThis <<anchor>> is in Child.\n* Sibling\nSibling body.\n";
    let anchor = InitialTarget::Jump(JumpTarget::Anchor("anchor".into()));
    let mut app = App::new(source, Path::new("x.org"), 80, 24);
    app.apply_initial_target(&anchor).unwrap();
    assert_eq!(app.view.source_lines[app.cursor], Some(9));
    let section = crate::tui::zoom_source_section(source, &anchor).unwrap();
    assert!(section.starts_with("** Child\n"));
    assert!(section.contains("This <<anchor>>"));
    assert!(!section.contains("Sibling body"));
    let id = InitialTarget::Jump(JumpTarget::Id("org:child".into()));
    assert_eq!(
        crate::tui::zoom_source_section(source, &id).unwrap(),
        section
    );
    let document = crate::document::OutlineDocument::from_source(
        &crate::mode::ORG_MODE,
        source,
        Path::new("x.org"),
    );
    let printed =
        print_zoomed_contents(&document, 80, Some(anchor), false, Default::default()).unwrap();
    assert!(printed.contains("This 🏳"));
    assert!(!printed.contains("Fake"));
}

#[test]
fn fast_id_lookup_uses_properties_and_rejects_duplicate_ids() {
    let source = "* Literal\n#+begin_src org\n:PROPERTIES:\n:ID: org:wanted\n:END:\n#+end_src  \n* Real\n:PROPERTIES:\n:ID: org:wanted\n:END:  \nBody.\n* Later\nOther.\n";
    let section = crate::tui::id_source_section(source, "org:wanted")
        .unwrap()
        .unwrap();
    assert_eq!(
        section,
        "* Real\n:PROPERTIES:\n:ID: org:wanted\n:END:  \nBody.\n"
    );
    assert!(crate::tui::id_source_section(source, "org:missing")
        .unwrap()
        .is_none());
    let duplicate = format!("{source}* Duplicate\n:PROPERTIES:\n:ID: org:wanted\n:END:\n");
    assert!(crate::tui::id_source_section(&duplicate, "org:wanted")
        .unwrap_err()
        .to_string()
        .contains("more than once"));
}

#[test]
fn targeted_first_view_preserves_source_position_and_fold_on_full_stage() {
    let mut source = String::new();
    for index in 0..120 {
        source.push_str(&format!("* Earlier {index}\nBody.\n"));
    }
    let target_offset = source.len();
    source.push_str("* Target\n| A | B |\n|---+---|\n| one | two |\n#+begin_src rust\nfn main() {}\n#+end_src\n* After\n");
    let target = InitialTarget::Jump(JumpTarget::Heading("Target".into()));
    let section = crate::tui::zoom_source_section(&source, &target).unwrap();
    let document = crate::document::OutlineDocument::from_source(
        &crate::mode::ORG_MODE,
        &source,
        Path::new("x.org"),
    );
    let mut first = App::from_document(
        &document.section(target_offset..target_offset + section.len()),
        Path::new("x.org"),
        80,
        24,
    );
    first.source_byte_base = target_offset;
    first.source_line_base = source[..target_offset]
        .bytes()
        .filter(|byte| *byte == b'\n')
        .count();
    first.folded.insert(0);
    first.reflow(80, 24);
    let full = App::from_document(&document, Path::new("x.org"), 80, 24);
    first.adopt_stage(full);
    assert!(first.folded.contains(&target_offset));
    assert_eq!(first.source_line_base, 0);
    assert_eq!(first.view.source_lines[first.cursor], Some(241));
    assert_eq!(first.source_byte_base, 0);
}

#[test]
fn unterminated_block_ends_at_next_heading_everywhere() {
    let source = "* A\n#+begin_src sh\necho hi\n* B\nbody b\n** C\nbody c\n";
    let target = InitialTarget::Jump(JumpTarget::Heading("B".into()));
    assert_eq!(
        crate::tui::zoom_source_section(source, &target).unwrap(),
        "* B\nbody b\n** C\nbody c\n"
    );
    let mut app = App::new(source, Path::new("x.org"), 80, 24);
    app.apply_initial_target(&target).unwrap();
    assert_eq!(app.view.source_lines[app.cursor], Some(4));
    let plain = crate::text::strip_ansi(&app.view.text);
    assert!(!plain.contains('│'), "{plain}");
    let has = |text: &str| plain.contains(&crate::render::with_bullets(text));
    assert!(has("{1} B") && has("{2} C"), "{plain}");
    assert!(crate::org_scan::block_ranges(source).is_empty());
    let closed = "* A\n#+begin_src sh\necho hi\n#+end_src\n* B\n";
    assert_eq!(crate::org_scan::block_ranges(closed), [(4, 37)]);
}

#[test]
fn jump_prefixes_ignore_spaces_after_the_colon() {
    assert!(matches!(crate::tui::parse_jump("id: org:x"), Ok(JumpTarget::Id(id)) if id == "org:x"));
    assert!(matches!(
        crate::tui::parse_jump("line: 7"),
        Ok(JumpTarget::Line(7))
    ));
    assert!(matches!(
        crate::tui::parse_jump("heading: B"),
        Ok(JumpTarget::Heading(text)) if text == "B"
    ));
}

#[test]
fn heading_jump_depth_selectors_filter_by_own_heading_level() {
    let source = "* Alpha\n** Bravo\n*** Charlie\n* Delta\n** Echo\n";
    let mut app = App::new(source, Path::new("x.org"), 80, 24);
    for (query, line) in [
        ("* Alpha", 1),
        ("** Bravo", 2),
        (">** Charlie", 3),
        ("<*** Bravo", 2),
    ] {
        app.apply_initial_target(&InitialTarget::Jump(JumpTarget::Heading(query.into())))
            .unwrap();
        assert_eq!(app.view.source_lines[app.cursor], Some(line));
    }
    assert!(app
        .apply_initial_target(&InitialTarget::Jump(JumpTarget::Heading(
            "** Charlie".into()
        )))
        .is_err());
}

#[test]
fn zoom_heading_matches_orderless_path_and_skips_block_text() {
    let source = "* Parent\n#+begin_src org\n,** TODO False target\n#+end_src\n** TODO Real target\nBody.\n*** Child\nNested.\n** Sibling\nOther.\n";
    let target = InitialTarget::Jump(JumpTarget::Heading("TODO Parent Real".into()));
    assert_eq!(
        crate::tui::zoom_source_section(source, &target).unwrap(),
        "** TODO Real target\nBody.\n*** Child\nNested.\n"
    );
    let exact = InitialTarget::Jump(JumpTarget::Heading("** Real TODO".into()));
    assert_eq!(
        crate::tui::zoom_source_section(source, &exact).unwrap(),
        crate::tui::zoom_source_section(source, &target).unwrap()
    );
    let wrong_depth = InitialTarget::Jump(JumpTarget::Heading("* Real".into()));
    assert!(crate::tui::zoom_source_section(source, &wrong_depth).is_err());
}
