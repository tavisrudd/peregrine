use super::*;

fn resolved_base(facts: &SourceFacts, offset: usize) -> Result<Option<PathBuf>, String> {
    facts
        .link_base(offset)
        .map_err(|error| error.to_string())?
        .map(|base| base.resolve(&WorkerPermit::for_test()))
        .transpose()
}

#[test]
fn canonical_comment_classification_agrees_in_both_providers() {
    let source = "* COMMENT\n** Hidden\n* COMMENT label\n** Also hidden\n* Visible\nLiteral body\n";
    let literal_start = source.find("Literal body").unwrap();
    let literals =
        crate::document::literals::Literals::new(vec![crate::document::literals::LiteralSpan {
            start: literal_start,
            end: source.len(),
            kind: crate::document::literals::LiteralKind::Text,
        }]);
    for facts in [
        SourceFacts::build(source, None).unwrap(),
        SourceFacts::build_with_literals(source, literals.view(0..source.len()), None).unwrap(),
    ] {
        assert_eq!(
            facts
                .headings
                .iter()
                .map(|heading| heading.metadata)
                .collect::<Vec<_>>(),
            [true, true, true, true, false]
        );
    }
}

#[test]
fn base_directory_sparse_lookup_keeps_last_declaration_per_owner() {
    let source = ":PROPERTIES:\n:BASE-DIRECTORY: /wrong-file\n:BASE-DIRECTORY: /file\n:END:\n* Parent\n:PROPERTIES:\n:BASE-DIRECTORY: wrong-parent\n:BASE-DIRECTORY: parent\n:END:\n** Child\n:PROPERTIES:\n:BASE-DIRECTORY: wrong-child\n:BASE-DIRECTORY: ../child\n:END:\nChild body\n* Sibling\nSibling body\n";
    let facts = SourceFacts::build(source, None).unwrap();
    assert_eq!(
        resolved_base(&facts, source.find("Child body").unwrap()).unwrap(),
        Some("/file/child".into())
    );
    assert_eq!(
        resolved_base(&facts, source.find("Sibling body").unwrap()).unwrap(),
        Some("/file".into())
    );
    let absent = SourceFacts::build(
        "* Ordinary\n:PROPERTIES:\n:ID: example\n:END:\nbody\n",
        None,
    )
    .unwrap();
    assert!(absent.base_directories.is_empty());
    assert_eq!(resolved_base(&absent, 0).unwrap(), None);
}

#[test]
fn identical_authored_recipes_share_prepared_identity() {
    let source = "* First\n:PROPERTIES:\n:BASE-DIRECTORY: /shared\n:END:\nFirst body\n** Left\n:PROPERTIES:\n:BASE-DIRECTORY: child\n:END:\nLeft body\n** Right\n:PROPERTIES:\n:BASE-DIRECTORY: child\n:END:\nRight body\n* Second\n:PROPERTIES:\n:BASE-DIRECTORY: /shared\n:END:\nSecond body\n";
    let facts = SourceFacts::build(source, None).unwrap();
    let at = |label| {
        facts
            .link_base(source.find(label).unwrap())
            .unwrap()
            .unwrap()
    };
    assert!(Arc::ptr_eq(&at("First body"), &at("Second body")));
    assert!(Arc::ptr_eq(&at("Left body"), &at("Right body")));
}

#[test]
fn absolute_child_resets_invalid_parent_and_relative_child_keeps_error() {
    let source = "* Parent\n:PROPERTIES:\n:BASE-DIRECTORY:\n:END:\n** Relative\n:PROPERTIES:\n:BASE-DIRECTORY: child\n:END:\nRelative body\n** Absolute\n:PROPERTIES:\n:BASE-DIRECTORY: /valid\n:END:\nAbsolute body\n* Sibling\nSibling body\n";
    let facts = SourceFacts::build(source, None).unwrap();
    assert!(resolved_base(&facts, source.find("Relative body").unwrap()).is_err());
    assert_eq!(
        resolved_base(&facts, source.find("Absolute body").unwrap()).unwrap(),
        Some("/valid".into())
    );
    assert_eq!(
        resolved_base(&facts, source.find("Sibling body").unwrap()).unwrap(),
        None
    );
}

#[test]
fn base_directory_home_expansion_is_retained_in_cold_facts() {
    let source = "* Node\n:PROPERTIES:\n:BASE-DIRECTORY: ~/notes\n:END:\n";
    let facts = SourceFacts::build(source, None).unwrap();
    match std::env::var_os("HOME") {
        Some(home) => assert_eq!(
            resolved_base(&facts, source.len()).unwrap(),
            Some(crate::file_link::normalize_path(
                &PathBuf::from(home).join("notes")
            ))
        ),
        None => assert!(resolved_base(&facts, source.len()).is_err()),
    }
}

#[test]
fn deep_base_lookup_allocates_nothing_and_retains_sparse_intervals() {
    let mut source = String::new();
    for depth in 1..=1024 {
        source.extend(std::iter::repeat_n('*', depth));
        source.push_str(" Node\n:PROPERTIES:\n:BASE-DIRECTORY: part\n:END:\n");
    }
    source.push_str("Target\n");
    let offset = source.find("Target").unwrap();
    let facts = SourceFacts::build(&source, None).unwrap();
    assert!(facts.base_directories.len() <= 2048);
    let expected = facts.link_base(offset).unwrap().unwrap();
    let ((), allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..1024 {
            let actual = facts
                .link_base(std::hint::black_box(offset))
                .unwrap()
                .unwrap();
            assert!(Arc::ptr_eq(&actual, &expected));
        }
    });
    assert_eq!(allocations, 0);
    let resolved = expected.resolve(&WorkerPermit::for_test()).unwrap();
    assert_eq!(resolved.components().count(), 1026);
}

#[test]
fn long_base_validation_checks_cancellation_between_bounded_chunks() {
    let value = "x".repeat(32 * 1024);
    let mut checks = 0;
    let result = prepare_directory(&value, None, &mut || {
        checks += 1;
        if checks == 3 {
            Err("cancelled".to_owned())
        } else {
            Ok(())
        }
    });
    assert_eq!(result.unwrap_err(), "cancelled");
    assert_eq!(checks, 3);
}

#[test]
fn header_links_respect_literal_title_bytes_and_keep_explicit_generated_links() {
    let source = "* Prefix :: [[file:fake.org][fake]] [[file:real.org][real]]\n";
    let start = source.find("[[file:fake").unwrap();
    let end = source.find(" [[file:real").unwrap();
    let literals = crate::document::literals::Literals::new(vec![
        crate::document::literals::LiteralSpan {
            start: 2,
            end: start,
            kind: crate::document::literals::LiteralKind::Text,
        },
        crate::document::literals::LiteralSpan {
            start,
            end,
            kind: crate::document::literals::LiteralKind::Text,
        },
    ]);
    let facts =
        SourceFacts::build_with_literals(source, literals.view(0..source.len()), None).unwrap();
    let heading = &facts.headings[0];
    let links = heading.title_links.as_ref().unwrap();
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].target, "file:real.org");
    assert_eq!(&heading.title[links[0].plain.clone()], "real");
    assert_eq!(
        &source[links[0].offset..links[0].offset + links[0].target.len()],
        "file:real.org"
    );
}

#[test]
fn card_metadata_reads_groups_and_dependencies() {
    let text = "* COMMENT meta\n:PROPERTIES:\n:CARD_ID: C776\n:GROUPS: C779, C780 C781\n:DEPENDS_ON: C778\n:END:\n* Body\n:PROPERTIES:\n:GROUPS: C1\n:END:\n";
    let facts = SourceFacts::build(text, None).unwrap();
    let card = facts.card_metadata().unwrap();
    assert_eq!(card.state, None);
    assert_eq!(card.groups, Some("C779, C780 C781"));
    assert_eq!(card.depends_on, Some("C778"));
    // The spans name the key without its colons and the trimmed value.
    let slice = |range: (usize, usize)| &text[range.0..range.1];
    let groups = card.groups_span.unwrap();
    assert_eq!(
        (slice(groups.key), slice(groups.value)),
        ("GROUPS", "C779, C780 C781")
    );
    let depends = card.depends_on_span.unwrap();
    assert_eq!(
        (slice(depends.key), slice(depends.value)),
        ("DEPENDS_ON", "C778")
    );
    let words = "C1,,C2 ../x C C3x c4 C1/../x"
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|word| is_card_id(word))
        .collect::<Vec<_>>();
    assert_eq!(words, ["C1", "C2"]);
    let plain = "* meta\n:PROPERTIES:\n:CARD_ID: C1\n:END:\n";
    let facts = SourceFacts::build(plain, None).unwrap();
    let card = facts.card_metadata().unwrap();
    assert_eq!((card.groups, card.depends_on), (None, None));
}

#[test]
fn card_metadata_requires_its_own_proven_meta_drawer() {
    for heading in ["meta", "COMMENT meta"] {
        let text = format!(
            "#+title: Review\n* {heading}\n:PROPERTIES:\n:CARD_ID: C483\n:TODO_STATE: WAITING\n:END:\n* Body\n"
        );
        let facts = SourceFacts::build(&text, None).unwrap();
        let state_key = text.find("TODO_STATE").unwrap();
        let state_value = text.find("WAITING").unwrap();
        assert_eq!(
            facts.card_metadata(),
            Some(CardMetadata {
                id: "C483",
                state: Some("WAITING"),
                groups: None,
                depends_on: None,
                groups_span: None,
                depends_on_span: None,
                state_span: Some(PropertySpan {
                    key: (state_key, state_key + "TODO_STATE".len()),
                    value: (state_value, state_value + "WAITING".len()),
                }),
            })
        );
        let state = text.find(":TODO_STATE:").unwrap();
        let literal = crate::document::literals::Literals::new(vec![
            crate::document::literals::LiteralSpan {
                start: state,
                end: state + ":TODO_STATE:".len(),
                kind: crate::document::literals::LiteralKind::Text,
            },
        ]);
        let facts =
            SourceFacts::build_with_literals(&text, literal.view(0..text.len()), None).unwrap();
        assert_eq!(facts.card_metadata().unwrap().state, None);
    }
    for text in [
        "* Other\n:PROPERTIES:\n:CARD_ID: C483\n:TODO_STATE: DONE\n:END:\n",
        "** meta\n:PROPERTIES:\n:CARD_ID: C483\n:END:\n",
        "* COMMENT other\n:PROPERTIES:\n:CARD_ID: C483\n:END:\n",
        "* meta\n:PROPERTIES:\n:TODO_STATE: DONE\n:END:\n* Other\n:PROPERTIES:\n:CARD_ID: C483\n:END:\n",
        "* meta\n:PROPERTIES:\n:CARD_ID: C483\n:TODO_STATE: DONE\n* Other\n",
    ] {
        assert!(
            SourceFacts::build(text, None)
                .unwrap()
                .card_metadata()
                .is_none(),
            "{text}"
        );
    }
}

#[test]
fn full_source_records_keep_hidden_descendants_and_properties() {
    let source = "#+TODO: NEXT | FINISHED\n* NEXT [#A] λ title :tag:\n:PROPERTIES:\n:ID: visible\n:CUSTOM_ID: local\n:END:\n** FINISHED child\n* COMMENT secret\n:PROPERTIES:\n:ID: hidden\n:END:\n** secret child\n* meta\n** bookkeeping\n";
    let facts = SourceFacts::build(source, None).unwrap();
    assert_eq!(facts.headings.len(), 6);
    let first = &facts.headings[0];
    assert_eq!(&source[first.title_range.clone()], "λ title");
    assert_eq!(first.keyword.as_deref(), Some("NEXT"));
    assert_eq!(facts.todo.kind("NEXT"), Some(false));
    assert_eq!(first.id.as_deref(), Some("visible"));
    assert_eq!(first.custom_id.as_deref(), Some("local"));
    assert_eq!(facts.headings[1].parent, Some(0));
    assert_eq!(facts.todo.kind("FINISHED"), Some(true));
    assert!(facts.headings[2..].iter().all(|heading| heading.metadata));
    assert_eq!(facts.headings[2].id.as_deref(), Some("hidden"));
}

#[test]
fn scanner_provider_agrees_with_reference_heading_records() {
    for source in [
        "* TODO\n* [#A] λ title :tag:\n** DONE final\n",
        "#+TODO: NEXT(n) WAIT | FINISHED\n* NEXT [#λ] text :tag: :other:\n* FINISHED\n",
        "*\tTab heading\n**  Empty :tag:\n* COMMENT hidden\n** Descendant\n",
        "#+begin_src org\n* Block terminates here\n#+end_src\n* End\n",
        "* Parent\n:PROPERTIES:\n:ID: p\n:END:\n*** skipped level\n** Sibling\n",
    ] {
        let facts = SourceFacts::build(source, None).unwrap();
        let reference = crate::render::visible_source(source, &crate::folds::Folds::new(), true);
        assert_eq!(
            facts.headings.len(),
            reference.headings.items.len(),
            "{source:?}"
        );
        for (record, heading) in facts.headings.iter().zip(&reference.headings.items) {
            assert_eq!(record.offset, heading.offset, "{source:?}");
            assert_eq!(record.level, heading.level);
            if !reference.headings.title(heading).is_empty() {
                assert_eq!(record.title_range, heading.title_range(), "{source:?}");
            }
            assert_eq!(
                record.title,
                crate::render::plain_title_text(reference.headings.title(heading))
            );
            assert_eq!(
                record.keyword.as_deref(),
                reference.headings.keyword(heading, source)
            );
        }
    }
}

#[test]
fn property_lookup_keeps_file_scope_duplicates_and_custom_ids() {
    let source = ":PROPERTIES:\n:ID: file-node\n:END:\n* First\n:PROPERTIES:\n:ID: duplicate\n:CUSTOM_ID: local\n:END:\n** Child\n* Last\n:PROPERTIES:\n:ID: duplicate\n:END:\n";
    let facts = SourceFacts::build(source, None).unwrap();
    let scope = 0..source.len();
    assert_eq!(
        facts
            .property_section("file-node", false, scope.clone())
            .unwrap(),
        Some((scope.clone(), false))
    );
    assert_eq!(
        facts
            .property_section("local", true, scope.clone())
            .unwrap(),
        Some((
            source.find("* First").unwrap()..source.find("* Last").unwrap(),
            true
        ))
    );
    assert!(
        facts
            .property_section("duplicate", false, scope)
            .unwrap_err()
            .contains("more than once")
    );
    let unclosed = "* Heading\n:PROPERTIES:\n:ID: unproved\n* Next\n";
    assert!(
        SourceFacts::build(unclosed, None)
            .unwrap()
            .property_section("unproved", false, 0..unclosed.len())
            .unwrap()
            .is_none()
    );
}

#[test]
fn literal_syntax_cannot_create_or_reassign_properties() {
    let projection = crate::test_fixtures::protected_syntax_projection();
    let source = projection.text.as_ref();
    let literals = &projection.literals;
    let facts =
        SourceFacts::build_with_literals(source, literals.view(0..source.len()), None).unwrap();
    assert_eq!(
        facts
            .property_section("file", false, 0..source.len())
            .unwrap(),
        Some((0..source.len(), false))
    );
    for id in ["fake", "hidden-key", "hidden-drawer"] {
        assert!(
            facts
                .property_section(id, false, 0..source.len())
                .unwrap()
                .is_none(),
            "{id}"
        );
    }
    let real = facts
        .headings
        .iter()
        .find(|heading| heading.title == "Real")
        .unwrap();
    assert!(real.id.is_none());
    assert_eq!(real.custom_id.as_deref(), Some("real"));
    assert!(
        facts
            .property_section("real", true, 0..source.len())
            .unwrap()
            .unwrap()
            .1
    );
    let root = facts
        .headings
        .iter()
        .find(|heading| heading.title == "Root")
        .unwrap();
    assert_eq!(
        facts
            .headings
            .iter()
            .filter(|heading| heading.offset >= root.offset)
            .count(),
        1
    );
    assert!(crate::org_scan::entry_shows_text(
        &source[root.offset..],
        false
    ));
    for show_drawers in [false, true] {
        assert!(facts.folds.body(root.offset, show_drawers));
    }
}

#[test]
fn long_line_scan_and_copy_stop_on_cancellation() {
    let line = "λ".repeat(100_000);
    let mut checks = 0;
    let mut scanner = crate::org_scan::structure(&line);
    let result = scanner.next_checked(&mut || {
        checks += 1;
        if checks == 4 {
            Err("cancelled".into())
        } else {
            Ok(())
        }
    });
    std::assert_matches!(result, Err(error) if error == "cancelled");
    assert_eq!(checks, 4);
    checks = 0;
    let result = copy_text(&line, &mut || {
        checks += 1;
        if checks == 4 {
            Err("cancelled".into())
        } else {
            Ok(())
        }
    });
    std::assert_matches!(result, Err(error) if error == "cancelled");
    assert_eq!(checks, 4);
}

#[test]
fn cancellation_stops_new_record_traversal_without_partial_facts() {
    for source in [
        "* Heading\n".repeat(500),
        format!("* Heading\n:LOGBOOK:\n{}:END:\n", "- hidden\n".repeat(500)),
    ] {
        let mut visits = 0;
        let result = SourceFacts::build_checked(
            &source,
            crate::document::literals::LiteralView::NONE,
            || {
                visits += 1;
                if visits == 8 {
                    Err("cancelled".into())
                } else {
                    Ok(())
                }
            },
        );
        assert!(matches!(result, Err(error) if error == "cancelled"));
        assert_eq!(visits, 8);
    }
}

#[test]
fn canonical_fold_queries_are_prepared_once_and_allocate_nothing() {
    let source = "* Root\n:LOGBOOK:\n- hidden\n:END:\n- item\n  body\n  - child\n** Empty\n#+caption: metadata\n";
    let (facts, visits) =
        crate::org_scan::tests::source_bytes_during(|| SourceFacts::build(source, None).unwrap());
    assert_eq!(
        visits,
        source.len(),
        "one physical scanner pass, including the drawer"
    );
    let item = source.find("- item").unwrap();
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..100 {
            assert_eq!(facts.folds.element(item), pere_core::mode::Element::Item);
            assert_eq!(facts.folds.items(item).len(), 2);
            assert!(facts.folds.body(0, false));
            assert!(!facts.folds.body(source.find("** Empty").unwrap(), false));
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn title_span_names_the_first_valued_title_line() {
    let text = "#+TITLE:\n# note\n  #+Title:   Real *title*  \n#+title: Later\n";
    let facts = SourceFacts::build(text, None).unwrap();
    let span = facts.title_span().unwrap();
    assert_eq!(&text[span.key.0..span.key.1], "Title");
    assert_eq!(&text[span.key.1..span.key.1 + 1], ":");
    assert_eq!(&text[span.value.0..span.value.1], "Real *title*");
    assert_eq!(
        SourceFacts::build("* Heading\n", None)
            .unwrap()
            .title_span(),
        None
    );
}

#[test]
fn visible_predecessors_skip_metadata_subtrees() {
    let facts = SourceFacts::build(
        "* A\n** B\n* COMMENT hidden\n** child\n*** grandchild\n* C\n",
        None,
    )
    .unwrap();
    let predecessors: Vec<_> = facts
        .headings
        .iter()
        .map(|heading| heading.visible_predecessor)
        .collect();
    assert_eq!(predecessors, [0, 1, 1, 1, 1, 5]);
    let first_hidden = SourceFacts::build("* COMMENT hidden\n** child\n* Visible\n", None).unwrap();
    assert_eq!(first_hidden.headings[0].visible_predecessor, usize::MAX);
    assert_eq!(first_hidden.headings[1].visible_predecessor, usize::MAX);
    assert_eq!(first_hidden.headings[2].visible_predecessor, 2);
}
