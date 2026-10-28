use super::*;

fn indexed(text: &str, files: bool, metadata: bool) -> Result<Vec<Entry>, String> {
    let path = PathBuf::from("/query/comments.org");
    let resource = crate::resource::ResourceData::from_file(text.as_bytes().to_vec(), None, &path);
    OrgQueries.entries(
        &WorkerPermit::for_test(),
        Arc::new(Source { path, resource }),
        files,
        metadata,
    )
}

#[test]
fn comment_subtrees_remain_hidden_until_the_outer_scope_ends() {
    let text = "* COMMENT\n** Hidden first\n*** COMMENT nested\n**** Hidden deep\n*** Hidden after nested\n** Hidden sibling\n* Visible λ\n** Visible child\n* COMMENT labelled\n** Hidden last\n* COMMENTARY\n* comment lower\n* Comment mixed\n";
    let entries = indexed(text, false, true).unwrap();
    assert_eq!(
        entries
            .iter()
            .map(|entry| entry.value("@title").unwrap())
            .collect::<Vec<_>>(),
        [
            "Visible λ",
            "Visible child",
            "COMMENTARY",
            "comment lower",
            "Comment mixed"
        ]
    );
    let file = indexed(text, true, true).unwrap().pop().unwrap();
    assert_eq!(file.start, text.find("* Visible λ").unwrap());
    assert_eq!(file.value("@line"), Some("7"));
    let facts = crate::document::structure::SourceFacts::build_with_context(
        text,
        crate::document::LiteralView::NONE,
        &Origins::default(),
        Path::new("/query"),
        None,
    )
    .unwrap();
    assert_eq!(
        entries.iter().map(|entry| entry.start).collect::<Vec<_>>(),
        facts
            .headings
            .iter()
            .filter(|heading| !heading.metadata)
            .map(|heading| heading.offset)
            .collect::<Vec<_>>()
    );
}

#[test]
fn literal_comment_examples_do_not_hide_content_or_choose_file_landing() {
    let text = "#+title: Literal examples\n#+begin_example\n,* COMMENT\n,** Fake child\n#+end_example\n* COMMENT\n** Hidden\n* Visible\n#+begin_src org\n,* COMMENT labelled\n:PROPERTIES:\n:FAKE: yes\n:END:\n#+end_src\n** Visible child\n";
    let entries = indexed(text, false, true).unwrap();
    assert_eq!(
        entries
            .iter()
            .map(|entry| entry.value("@title").unwrap())
            .collect::<Vec<_>>(),
        ["Visible", "Visible child"]
    );
    assert!(entries.iter().all(|entry| entry.value("FAKE").is_none()));
    let file = indexed(text, true, true).unwrap().pop().unwrap();
    assert_eq!(file.start, text.find("* Visible\n").unwrap());
}

#[test]
fn all_hidden_files_keep_the_original_fallback_and_file_metadata_policy() {
    let text = "#+title: Hidden file\n:PROPERTIES:\n:ROOT: yes\n:END:\n* COMMENT META\n:PROPERTIES:\n:CARD_ID: C14\n:END:\n** Hidden child\n* COMMENT\n** Another hidden child\n";
    assert!(indexed(text, false, true).unwrap().is_empty());
    for metadata in [false, true] {
        let file = indexed(text, true, metadata).unwrap().pop().unwrap();
        assert_eq!(file.start, 0);
        assert_eq!(file.range, 0..text.len());
        assert_eq!(file.value("@line"), Some("1"));
        assert_eq!(file.value("ROOT"), Some("yes"));
        assert_eq!(file.value("CARD_ID"), metadata.then_some("C14"));
    }
    let ambiguous = "* COMMENT meta\n* MeTa\n";
    assert!(indexed(ambiguous, true, true)
        .err()
        .unwrap()
        .contains("ambiguous file metadata"));
    assert!(indexed(ambiguous, false, false).unwrap().is_empty());
    let duplicate = "* COMMENT meta\n:PROPERTIES:\n:CARD_ID: C14\n:CARD_ID: C15\n:END:\n";
    assert!(indexed(duplicate, true, true)
        .err()
        .unwrap()
        .contains("duplicate property CARD_ID"));
}
