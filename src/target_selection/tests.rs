use super::*;

thread_local! {
    static CANONICALIZATIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(crate) fn record_canonicalization() {
    CANONICALIZATIONS.update(|n| n + 1);
}

pub(crate) fn canonicalizations() -> usize {
    CANONICALIZATIONS.with(std::cell::Cell::get)
}

#[test]
fn lexical_file_identity_shares_selector_parsing_without_filesystem_access() {
    let path = Path::new("/project/origin.org");
    let before = canonicalizations();
    for target in ["file:::*Destination", "file:origin.org::*Destination"] {
        let (_, search, same) = lexical_file_selector(path, target).unwrap();
        assert!(same);
        assert_eq!(search, "*Destination");
        assert!(
            internal_link("* Destination\n", path, target)
                .unwrap()
                .is_some()
        );
    }
    assert!(
        !lexical_file_selector(path, "file:alias.org::*Destination")
            .unwrap()
            .2
    );
    assert!(
        !lexical_file_selector(path, "file:../project/origin.org::*Destination")
            .unwrap()
            .2
    );
    assert!(lexical_file_selector(path, "file:origin.org").is_none());
    assert_eq!(canonicalizations(), before);
}

#[test]
fn prepared_selection_rebases_sections_and_rejects_replacement() {
    let text = "* Earlier\nBody.\n* Café\nText 🏳.\n** Child\nMore.\n* After\n";
    let document =
        OutlineDocument::from_source(&crate::document::mode::ORG_MODE, text, Path::new("n.org"));
    let target = InitialTarget::Jump(JumpTarget::Heading("Café".into()));
    let selected = select_prepared_section(&document, &target).unwrap();
    let range = selected.local_range(&document).unwrap();
    assert_eq!(
        &document[range.clone()],
        "* Café\nText 🏳.\n** Child\nMore.\n"
    );
    let section = document.section(range.clone());
    assert_eq!(selected.local_range(&section), Some(0..section.len()));
    let nested = select_prepared_section(
        &section,
        &InitialTarget::Jump(JumpTarget::Heading("Child".into())),
    )
    .unwrap();
    let local = nested.local_range(&section).unwrap();
    let canonical = nested.local_range(&document).unwrap();
    assert_eq!(canonical.start, range.start + local.start);
    assert_eq!(&section[local], &document[canonical]);
    let replacement =
        OutlineDocument::from_source(&crate::document::mode::ORG_MODE, text, Path::new("n.org"));
    assert!(selected.local_range(&replacement).is_none());
    assert!(
        selected
            .local_range(&document.section(0..range.start))
            .is_none()
    );
}

#[test]
fn prepared_id_retains_duplicate_errors_and_scoped_file_nodes() {
    let text = ":PROPERTIES:\n:ID: file-node\n:END:\n* Café\n:PROPERTIES:\n:ID: node\n:END:\nBody.\n* Other\n:PROPERTIES:\n:ID: node\n:END:\n";
    let document =
        OutlineDocument::from_source(&crate::document::mode::ORG_MODE, text, Path::new("n.org"));
    let (file, heading) = select_prepared_id(&document, "file-node", document.canonical_range())
        .unwrap()
        .unwrap();
    assert!(!heading);
    assert_eq!(file.local_range(&document), Some(0..document.len()));
    assert!(
        select_prepared_id(&document, "node", document.canonical_range())
            .err()
            .unwrap()
            .contains("more than once")
    );
    let end = document.find("* Other").unwrap();
    let scope = document.find("* Café").unwrap()..end;
    let section = document.section(scope.clone());
    let (node, heading) = select_prepared_id(&section, "node", scope)
        .unwrap()
        .unwrap();
    assert!(heading);
    assert_eq!(node.local_range(&section), Some(0..section.len()));
}
