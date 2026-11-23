use super::*;
#[test]
fn watched_content_keeps_provider_origin_requirements() {
    let path = Path::new("provider-update-origins.org");
    let mode = &crate::document::mode::runtime::test_provider::DERIVED;
    let runtime = mode.create_runtime(path, &crate::test_fixtures::catalog());
    let resource = crate::resource::ResourceData::new(b"* Host\n".to_vec(), None);
    let mut content = crate::document::mode::runtime::Content {
        resource,
        projection: Projection::plain("* Generated\n".into()),
        diagnostics: Default::default(),
    };
    assert_eq!(
        OutlineDocument::from_content(mode, &content, path, &runtime)
            .err()
            .unwrap(),
        "Transformed mode content requires explicit source origins"
    );
    // An explicit generated gap is valid, but grants no physical origin.
    content.projection.origins = Some(origins::Origins::default());
    let document = OutlineDocument::from_content(mode, &content, path, &runtime).unwrap();
    assert!(document.origins().resolve(0).is_none());
    // A mapping validated for different bytes is still rejected here.
    content.projection.origins = Some(origins::Origins::identity(
        content.resource.text().unwrap(),
        path,
        content.resource.clone(),
    ));
    assert!(OutlineDocument::from_content(mode, &content, path, &runtime).is_err());
    content.projection.text = Cow::Borrowed("* Host\n");
    content.projection.origins = None;
    assert!(OutlineDocument::from_content(mode, &content, path, &runtime).is_ok());
}

#[test]
fn canonical_content_diagnostics_survive_sections_and_report_once() {
    let resource = crate::resource::ResourceData::new(b"* One\nBody\n* Two\n".to_vec(), None);
    let content = crate::document::mode::runtime::Content {
        resource: resource.clone(),
        projection: Projection {
            anchors: Default::default(),
            appearance: Vec::new(),
            actions: Default::default(),
            text: Cow::Owned(resource.text().unwrap().to_owned()),
            literals: Literals::default(),
            source_spans: Vec::new(),
            origins: None,
        },
        diagnostics: vec!["Prepared content warning".into()].into(),
    };
    let document = OutlineDocument::from_content(
        &crate::document::mode::ORG_MODE,
        &content,
        Path::new("/immutable/diagnostics.org"),
        &crate::document::mode::ORG_MODE.create_runtime(
            Path::new("/immutable/diagnostics.org"),
            &crate::test_fixtures::catalog(),
        ),
    )
    .unwrap();
    let section = document.section(0..6);
    assert_eq!(
        section.claim_diagnostics().unwrap(),
        ["Prepared content warning"]
    );
    assert!(document.whole().claim_diagnostics().is_none());
    assert!(content.diagnostics.claim().is_none());
    assert_eq!(document.diagnostics().len(), 1);
}
