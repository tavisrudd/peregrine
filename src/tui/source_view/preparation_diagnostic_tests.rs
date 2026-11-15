use super::*;
#[test]
fn literal_preparation_diagnostics_belong_to_shared_source_interpretation() {
    let path = PathBuf::from("/immutable/source-diagnostics.rs");
    let link = FileLink {
        path: path.clone(),
        revision: Some("snapshot".into()),
        line: None,
        search: None,
        column: None,
    };
    let resource =
        crate::resource::ResourceData::new(b"fn example() {}\n".to_vec(), link.revision.clone());
    let diagnostics: crate::mode::runtime::Diagnostics =
        vec!["Literal preparation warning".into()].into();
    let view = SourceView::from_prepared_resource(
        &link,
        &crate::mode::RUST_MODE,
        (100, 30),
        resource,
        crate::mode::RUST_MODE.create_runtime(&path, &crate::test_fixtures::catalog()),
        diagnostics.clone(),
    )
    .unwrap();
    let peer = view.attached_view(54, 30);
    assert_eq!(
        peer.buffer.diagnostics.claim().unwrap(),
        ["Literal preparation warning"]
    );
    assert!(view.buffer.diagnostics.claim().is_none());
    assert!(diagnostics.claim().is_none());
}
