use super::*;
use crate::document::{Escapes, OutlineDocument};
use crate::folds::Folds;
use crate::mode::MARKDOWN_MODE;
use crate::render::{LITERAL_CODE, LITERAL_ESCAPED, ParagraphLayout};
use std::path::Path;

#[test]
fn structural_floor_and_cell_safe_clip() {
    assert!(table_needs_clipping(2, 8));
    assert!(!table_needs_clipping(2, 9));
    assert!(table_needs_clipping(usize::MAX, 1));
    for (input, width, expected) in [
        ("a界z", 0, ""),
        ("a界z", 1, "a"),
        ("a界z", 2, "a"),
        ("a界z", 3, "a界"),
        ("e\u{301}x", 1, "e\u{301}"),
        ("a☀\u{fe0f}z", 2, "a"),
        ("a👩\u{200d}💻z", 3, "a👩\u{200d}💻"),
    ] {
        let mut text = input.to_owned();
        let mut runs = Vec::new();
        let mut drawn = Vec::new();
        assert!(clip_table_row::<false>(
            faces::current(),
            &mut text,
            &mut runs,
            (0, 0),
            width,
            &mut drawn,
            0,
            false,
        ));
        assert_eq!(text, expected, "{input:?} width {width}");
    }
    let mut text = String::with_capacity(64);
    let mut runs = Vec::new();
    let mut drawn = Vec::new();
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..32 {
            text.clear();
            text.push_str("a界z");
            assert!(clip_table_row::<false>(
                faces::current(),
                &mut text,
                &mut runs,
                (0, 0),
                2,
                &mut drawn,
                0,
                false,
            ));
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn reference_table_recipes_replay_cells_rules_and_empty_anchors() {
    use crate::render::{
        conversion::{Facts, Joined, Layout, Policy},
        provenance::{self, Kind, Run},
    };
    use std::sync::Arc;
    for line in [
        "| *alpha beta 界👩‍💻 gamma* | [[file:x][linked words]] | 12 | |",
        "| tab\tvalue and more words | 3.5 | short | |",
        "| | | | |",
        "| short | | 12 | |",
        "|---+---+---+---|",
    ] {
        let structure = super::super::visible_source(line, &Folds::new(), true);
        let facts = Arc::new(Facts::default());
        let mut joined = Joined::default();
        for color in [false, true] {
            for decorations in [Decorations::Terminal, Decorations::Plain] {
                joined.configure(
                    Some(facts.clone()),
                    41,
                    Policy {
                        theme: 0,
                        plain: decorations.is_plain(),
                        color,
                        markers: false,
                    },
                );
                for available in [100, 54, 18] {
                    let mut widths = [30, 14, 12, 2];
                    fit_table_widths(&mut widths, &[4, 3, 2, 1], available);
                    let mut oracle = Vec::new();
                    let mut expected_links = Vec::new();
                    let expected_rows = render_table_row::<true>(
                        line,
                        0,
                        &widths,
                        structure.markup(faces::current()),
                        color,
                        decorations,
                        &StableHashMap::default(),
                        (&mut expected_links, &mut oracle),
                        None,
                    );
                    for limit in 1..expected_rows.len() {
                        let mut bounded_runs = Vec::new();
                        let mut bounded_links = Vec::new();
                        let bounded = render_table_row_with_budget::<true>(
                            line,
                            0,
                            &widths,
                            structure.markup(faces::current()),
                            color,
                            decorations,
                            &StableHashMap::default(),
                            (&mut bounded_links, &mut bounded_runs),
                            None,
                            Some(limit),
                        );
                        assert_eq!(bounded.len(), limit);
                        assert_eq!(
                            bounded
                                .iter()
                                .map(|row| pere_text::strip_ansi(row))
                                .collect::<Vec<_>>(),
                            expected_rows
                                .iter()
                                .take(limit)
                                .map(|row| pere_text::strip_ansi(row))
                                .collect::<Vec<_>>(),
                        );
                    }
                    let mut layout = Layout::default();
                    let mut scratch = Vec::new();
                    let mut emitted = Vec::new();
                    let mut links = Vec::new();
                    let rows = render_table_row::<true>(
                        line,
                        0,
                        &widths,
                        structure.markup(faces::current()),
                        color,
                        decorations,
                        &StableHashMap::default(),
                        (&mut links, &mut emitted),
                        Some((&mut joined, &mut layout, &mut scratch)),
                    );
                    assert_eq!(rows, expected_rows);
                    assert_eq!(emitted, oracle);
                    assert_eq!(links, expected_links);
                    let mut start = 0;
                    let mut replay = Vec::new();
                    for row in &rows {
                        replay.clear();
                        assert!(layout.replay_window(start..start + row.len(), &mut replay));
                        let mut expected = Vec::new();
                        provenance::compose(
                            &mut expected,
                            &[Run {
                                kind: Kind::Copied,
                                rendered: start..start + row.len(),
                                source: start..start + row.len(),
                            }],
                            &oracle,
                        );
                        assert_eq!(replay, expected, "width {available}, row {row:?}");
                        start += row.len();
                    }
                    // Replay consumes immutable leases after Joined scratch
                    // clears, without parsing or a canonical Facts lock.
                    let (_, allocations) = crate::alloc_count::count_allocations(|| {
                        for _ in 0..32 {
                            let mut start = 0;
                            for row in &rows {
                                replay.clear();
                                assert!(
                                    layout.replay_window(start..start + row.len(), &mut replay)
                                );
                                start += row.len();
                            }
                        }
                    });
                    assert_eq!(allocations, 0);
                }
            }
        }
    }
}

#[test]
fn warmed_recipe_construction_adds_no_allocations_to_reference_tables() {
    use crate::render::conversion::{Facts, Joined, Layout, Policy};
    let line = "| *alpha beta* and plain words | [[file:x][linked words]] | |";
    let structure = super::super::visible_source(line, &Folds::new(), true);
    let labels = StableHashMap::default();
    let mut joined = Joined::default();
    joined.configure(
        Some(std::sync::Arc::new(Facts::default())),
        41,
        Policy {
            theme: 0,
            plain: false,
            color: true,
            markers: false,
        },
    );
    let mut layout = Layout::default();
    let mut scratch = Vec::new();
    let mut proof = Vec::new();
    let mut links = Vec::new();
    for _ in 0..3 {
        layout.clear();
        links.clear();
        render_table_row::<true>(
            line,
            0,
            &[8, 8, 2],
            structure.markup(faces::current()),
            true,
            Decorations::Terminal,
            &labels,
            (&mut links, &mut proof),
            Some((&mut joined, &mut layout, &mut scratch)),
        );
    }
    let (_, oracle_allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..8 {
            links.clear();
            render_table_row::<true>(
                line,
                0,
                &[8, 8, 2],
                structure.markup(faces::current()),
                true,
                Decorations::Terminal,
                &labels,
                (&mut links, &mut proof),
                None,
            );
        }
    });
    let (_, recipe_allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..8 {
            layout.clear();
            links.clear();
            render_table_row::<true>(
                line,
                0,
                &[8, 8, 2],
                structure.markup(faces::current()),
                true,
                Decorations::Terminal,
                &labels,
                (&mut links, &mut proof),
                Some((&mut joined, &mut layout, &mut scratch)),
            );
        }
    });
    // Existing reference construction uses 133 allocations per fixture render.
    assert!(
        oracle_allocations <= 1064,
        "reference construction exceeded its warmed ceiling: {oracle_allocations}"
    );
    assert!(
        recipe_allocations <= oracle_allocations,
        "recipe capture added allocations: {recipe_allocations} versus {oracle_allocations}"
    );
}

#[test]
fn missing_continuation_cells_do_not_borrow_empty_source_anchors() {
    use crate::render::{
        conversion::{Facts, Joined, Layout, Policy},
        provenance::Kind,
    };
    let line = "| many long words that wrap | |";
    let structure = super::super::visible_source(line, &Folds::new(), true);
    let mut joined = Joined::default();
    joined.configure(
        Some(std::sync::Arc::new(Facts::default())),
        41,
        Policy {
            theme: 0,
            plain: false,
            color: false,
            markers: false,
        },
    );
    let mut layout = Layout::default();
    let mut scratch = Vec::new();
    let mut proof = Vec::new();
    let rows = render_table_row::<true>(
        line,
        0,
        &[6, 2, 2],
        structure.markup(faces::current()),
        false,
        Decorations::Terminal,
        &StableHashMap::default(),
        (&mut Vec::new(), &mut proof),
        Some((&mut joined, &mut layout, &mut scratch)),
    );
    assert!(rows.len() > 1);
    let mut start = 0;
    for (index, row) in rows.iter().enumerate() {
        let mut replay = Vec::new();
        assert!(layout.replay_window(start..start + row.len(), &mut replay));
        let anchors = replay
            .iter()
            .filter(|run| run.kind == Kind::Copied && run.rendered.is_empty())
            .count();
        assert_eq!(
            anchors,
            usize::from(index == 0),
            "only the real empty cell has a source anchor"
        );
        start += row.len();
    }
}

#[test]
fn a_refused_cell_lease_discards_the_entire_local_row_recipe() {
    use crate::render::{
        conversion::{Conversion, Facts, Joined, Layout},
        provenance::Run,
    };
    struct RefuseSecond<'a> {
        sink: (&'a mut Joined, &'a mut Layout, &'a mut Vec<Run>),
        admitted: usize,
    }
    impl TableRecipeSink for RefuseSecond<'_> {
        type Checkpoint = super::super::conversion::Checkpoint;
        fn cell_start(&self) -> usize {
            self.sink.cell_start()
        }
        fn cell_window(&self, start: usize) -> std::ops::Range<usize> {
            self.sink.cell_window(start)
        }
        fn copy(&mut self, copy: Run, proof: &[Run]) {
            self.sink.copy(copy, proof);
        }
        fn admit(&mut self, conversion: &Conversion, start: usize) {
            self.admitted += 1;
            if self.admitted != 2 {
                self.sink.admit(conversion, start);
            }
        }
        fn checkpoint(&self) -> Self::Checkpoint {
            self.sink.checkpoint()
        }
        fn rollback(&mut self, checkpoint: Self::Checkpoint) {
            self.sink.rollback(checkpoint);
        }
        fn register(
            &mut self,
            window: std::ops::Range<usize>,
            checkpoint: Self::Checkpoint,
            source_bearing: bool,
        ) {
            self.sink.register(window, checkpoint, source_bearing);
        }
        fn capture(
            &mut self,
            cell: &std::ops::Range<usize>,
            window: std::ops::Range<usize>,
            destination: usize,
        ) -> bool {
            self.sink.capture(cell, window, destination)
        }
    }
    let line = "| first words | second words |";
    let structure = super::super::visible_source(line, &Folds::new(), true);
    let mut joined = Joined::default();
    joined.configure(
        Some(std::sync::Arc::new(Facts::default())),
        41,
        super::super::conversion::Policy {
            theme: 0,
            plain: false,
            color: false,
            markers: false,
        },
    );
    let mut layout = Layout::default();
    let mut scratch = Vec::new();
    let mut proof = Vec::new();
    let rows = render_table_row_with::<true, _>(
        line,
        0,
        &[6, 6],
        structure.markup(faces::current()),
        false,
        Decorations::Terminal,
        &StableHashMap::default(),
        (&mut Vec::new(), &mut proof),
        RefuseSecond {
            sink: (&mut joined, &mut layout, &mut scratch),
            admitted: 0,
        },
        None,
    );
    let text = rows.concat();
    assert!(Conversion::validates(&text, &proof, line, 0));
    let mut replay = Vec::new();
    layout.positions_window(0..text.len(), &mut replay);
    assert!(
        replay.is_empty(),
        "accepted neighboring cell cannot retain a partial recipe"
    );
    let mut start = 0;
    for row in &rows {
        assert!(!layout.replay_window(start..start + row.len(), &mut replay));
        start += row.len();
    }
}

#[test]
fn shared_table_rows_have_complete_classification_and_source_proof() {
    use crate::render::{conversion::Conversion, provenance::Kind};
    for line in [
        "| *alpha beta gamma* | 12 |",
        "| tab\tvalue | [[file:x][label words]] |",
        "|---+---|",
    ] {
        let structure = super::super::visible_source(line, &crate::folds::Folds::new(), true);
        for color in [false, true] {
            for widths in [[12, 12], [6, 6]] {
                let mut runs = Vec::new();
                let rows = render_table_row::<true>(
                    line,
                    0,
                    &widths,
                    structure.markup(faces::current()),
                    color,
                    Decorations::Terminal,
                    &StableHashMap::default(),
                    (&mut Vec::new(), &mut runs),
                    None,
                );
                let text = rows.concat();
                assert!(
                    Conversion::validates(&text, &runs, line, 0),
                    "line={line:?}, widths={widths:?}, color={color}"
                );
                assert!(
                    runs.iter()
                        .filter(|run| run.kind == Kind::Copied)
                        .all(|run| text.get(run.rendered.clone()) == line.get(run.source.clone()))
                );
                for omitted in 0..runs.len() {
                    if runs[omitted].rendered.is_empty() {
                        continue;
                    }
                    let mut incomplete = runs.clone();
                    incomplete.remove(omitted);
                    assert!(!Conversion::validates(&text, &incomplete, line, 0));
                }
                let (_, allocations) = crate::alloc_count::count_allocations(|| {
                    for _ in 0..32 {
                        assert!(Conversion::validates(&text, &runs, line, 0));
                    }
                });
                assert_eq!(allocations, 0);
            }
        }
    }
}

#[test]
fn only_projected_literal_pipes_are_cell_text_without_allocating() {
    let line = "  | | aé\\|b | `x|y` ||  ";
    let escaped = line.find("\\|").unwrap();
    let code = line.find('`').unwrap();
    let spans = [
        (escaped, escaped + 2, LITERAL_ESCAPED),
        (code, code + 5, LITERAL_CODE),
    ];
    let markup = Markup::new(faces::current(), &spans, &[], &[]);
    let cells: Vec<_> = table_cells(line, 0, markup).unwrap().collect();
    assert_eq!(cells, [" ", " aé\\|b ", " `x|y` ", ""]);
    let plain_org = Markup::new(faces::current(), &[], &[], &[]);
    assert_eq!(table_cells(line, 0, plain_org).unwrap().count(), 6);
    let (count, allocations) = crate::alloc_count::count_allocations(|| {
        let mut count = 0;
        for _ in 0..100 {
            count += table_cells(line, 0, markup).unwrap().count();
        }
        count
    });
    assert_eq!(count, 400);
    assert_eq!(allocations, 0);
}

#[test]
fn a_row_never_scans_unrelated_later_markup() {
    let line = "| *one* | two |";
    let mut spans = vec![(2, 7, orgize::SyntaxKind::BOLD)];
    spans.extend((1..100_000).map(|row| {
        (
            row * line.len(),
            row * line.len() + 5,
            orgize::SyntaxKind::BOLD,
        )
    }));
    let markup = Markup::new(faces::current(), &spans, &[], &[]);
    assert_eq!(row_spans(markup, 0, line.len()).len(), 1);
    assert_eq!(table_cells(line, 0, markup).unwrap().count(), 2);
    assert_eq!(row_spans(markup, 99_999 * line.len(), line.len()).len(), 1);
}

#[test]
fn escaped_pipes_keep_columns_source_rows_and_wrapped_link_ownership() {
    let input = "# Earlier\n\nProse.\n\n# Table\n\n\
                     | Form | Meaning |\n|---|---|\n\
                     | aé\\|b and `x \\| y` plus \\|\\| | [alpha beta gamma delta epsilon](https://example.invalid/first) |\n\
                     | [before](https://example.invalid/before) \\| after | [second](https://example.invalid/second) |\n";
    for escapes in [Escapes::Dropped, Escapes::Typed] {
        let document = OutlineDocument::from_source_with(
            &MARKDOWN_MODE,
            input,
            Path::new("missing-fixture.md"),
            escapes,
        );
        let start = document.find("* Table").unwrap();
        let section = document.section(start..document.len());
        for width in [100, 54, 30] {
            let layout = ParagraphLayout {
                fill_column: width,
                markdown: true,
                keywords: None,
                headings: Default::default(),
                decorations: Decorations::Terminal,
            };
            let mut view = crate::render::render_view_with_layout(
                &section,
                width,
                true,
                &Folds::new(),
                false,
                layout,
                section.literals().view(0..section.len()),
            );
            let text = pere_text::strip_ansi(&view.text);
            let rows: Vec<_> = text.lines().filter(|line| line.contains('│')).collect();
            assert!(rows.iter().any(|line| line.contains("Form")), "{text}");
            assert!(
                rows.iter().all(|line| line.matches('│').count() == 3),
                "{text}"
            );
            if escapes == Escapes::Typed {
                let plain = crate::render::render_view_with_layout(
                    &section,
                    width,
                    false,
                    &Folds::new(),
                    false,
                    layout.with_decorations(Decorations::Plain),
                    section.literals().view(0..section.len()),
                );
                assert!(
                    plain.text.contains("aé\\|b and `x \\| y` plus \\|\\|"),
                    "{}",
                    plain.text
                );
                assert!(!plain.text.contains("\\ |"), "{}", plain.text);
            } else {
                assert!(!text.contains('\\'), "{text}");
                assert!(text.contains("aé|b"), "{text}");
            }
            view.index_rows();
            let targets: Vec<_> = view
                .drawn
                .iter()
                .map(|drawn| drawn.target_text(&section))
                .collect();
            assert!(
                targets
                    .iter()
                    .any(|target| target == "https://example.invalid/first"),
                "{targets:?}"
            );
            assert!(
                targets
                    .iter()
                    .any(|target| target == "https://example.invalid/before"),
                "{targets:?}"
            );
            assert!(
                targets
                    .iter()
                    .any(|target| target == "https://example.invalid/second"),
                "{targets:?}"
            );
            for target in [
                "https://example.invalid/first",
                "https://example.invalid/before",
                "https://example.invalid/second",
            ] {
                assert!(
                    view.index
                        .links
                        .iter()
                        .any(|hit| hit.drawn.target_text(&section) == target),
                    "missing indexed target {target}"
                );
            }
            for hit in &view.index.links {
                let row = view.plain_row(hit.row);
                assert!(view.source_lines[hit.row].is_some_and(|line| line == 5 || line == 6));
                let shown: String = row
                    .chars()
                    .skip(hit.start)
                    .take(hit.end - hit.start)
                    .collect();
                let shown = shown.trim_start_matches('↪').trim();
                let target = hit.drawn.target_text(&section);
                let label = match target.as_str() {
                    "https://example.invalid/first" => "alpha beta gamma delta epsilon",
                    "https://example.invalid/before" => "before",
                    "https://example.invalid/second" => "second",
                    _ => panic!("unexpected target: {target}"),
                };
                assert!(
                    !shown.is_empty() && label.contains(shown),
                    "target={target} shown={shown:?} row={row:?}"
                );
            }
        }
    }
}

#[test]
fn key_column_yields_to_the_described_text_on_narrow_frames() {
    // Phone width: the fitted key column shrinks so the text keeps 28 cells.
    let mut widths = [19, 24];
    yield_key_column(&mut widths, 200, 51);
    assert_eq!(widths, [16, 28]);
    // A desktop frame leaves a fitted layout alone.
    let mut widths = [25, 65];
    yield_key_column(&mut widths, 200, 97);
    assert_eq!(widths, [25, 65]);
    // Too narrow even for that: the keys keep their minimum and wrap.
    let mut widths = [20, 10];
    yield_key_column(&mut widths, 200, 37);
    assert_eq!(widths, [16, 14]);
    // Short text never takes more than its longest cell.
    let mut widths = [30, 10];
    yield_key_column(&mut widths, 10, 51);
    assert_eq!(widths, [30, 10]);
}

#[test]
fn key_column_attribute_marks_only_the_table_below_it() {
    let source = format!("* H\n{KEY_COLUMN_ATTRIBUTE}\n#+name: keys\n| a | b |\n\n| c | d |\n");
    let first = source.find("| a").unwrap();
    let second = source.find("| c").unwrap();
    assert!(table_has_key_column(&source, first));
    assert!(!table_has_key_column(&source, second));
    assert!(!table_has_key_column("| a | b |\n", 0));
}

/// The keyword's value is an Org attribute list: other properties, spacing,
/// case and several attribute lines do not hide the property.
#[test]
fn key_column_attribute_is_read_as_an_attribute_list() {
    let marked = |above: &str| {
        let source = format!("{above}| a | b |\n");
        table_has_key_column(&source, source.find("| a").unwrap())
    };
    assert!(marked("#+attr_pere: :key-column t :foo bar\n"));
    assert!(marked("#+ATTR_PERE:   :foo bar   :key-column   yes\n"));
    assert!(marked(
        "#+attr_pere: :key-column t\n#+attr_pere: :foo bar\n"
    ));
    assert!(marked(
        "#+attr_pere: :foo bar\n#+caption: Keys\n#+attr_pere: :key-column t\n"
    ));
    assert!(!marked("#+attr_pere: :key-column nil\n"));
    assert!(!marked("#+attr_pere: :key-column :foo bar\n"));
    assert!(!marked("#+attr_pere: :key-column\n"));
    assert!(!marked("#+attr_html: :key-column t\n"));
    // A blank line ends the affiliated keywords.
    assert!(!marked("#+attr_pere: :key-column t\n\n"));
}

#[test]
fn key_column_first_attribute_occurrence_wins() {
    let source = "#+attr_pere: :key-column t\n#+attr_pere: :key-column nil\n| a | b |\n";
    assert!(table_has_key_column(source, source.find("| a").unwrap()));
    let source = "#+attr_pere: :key-column nil :key-column t\n| a | b |\n";
    assert!(!table_has_key_column(source, source.find("| a").unwrap()));
}

#[test]
fn key_column_property_and_nil_are_case_sensitive() {
    for (attribute, expected) in [(":KEY-COLUMN t", false), (":key-column NIL", true)] {
        let source = format!("#+attr_pere: {attribute}\n| a | b |\n");
        assert_eq!(
            table_has_key_column(&source, source.find("| a").unwrap()),
            expected
        );
    }
}

#[test]
fn key_column_scan_stops_at_non_affiliated_lines() {
    for boundary in ["#+end_src", "#+title: Title"] {
        let source =
            format!("#+begin_src org\n#+attr_pere: :key-column t\n{boundary}\n| a | b |\n");
        assert!(!table_has_key_column(&source, source.find("| a").unwrap()));
    }
}

#[test]
fn key_column_scan_crosses_org_affiliated_keywords() {
    for keyword in [
        "CAPTION[short]",
        "DATA",
        "HEADER",
        "HEADERS",
        "LABEL",
        "NAME",
        "PLOT",
        "RESNAME",
        "RESULT",
        "RESULTS",
        "SOURCE",
        "SRCNAME",
        "TBLNAME",
        "ATTR_HTML",
    ] {
        let source = format!("#+attr_pere: :key-column t\n#+{keyword}: value\n| a | b |\n");
        assert!(
            table_has_key_column(&source, source.find("| a").unwrap()),
            "{keyword}"
        );
    }
}
