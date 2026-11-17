use super::*;
use crate::tui::tests::support::file_link;

#[test]
fn literal_preparation_diagnostics_belong_to_shared_source_interpretation() {
    let path = PathBuf::from("/immutable/source-diagnostics.rs");
    let link = FileLink {
        revision: Some("snapshot".into()),
        ..file_link(path.clone())
    };
    let resource =
        crate::resource::ResourceData::new(b"fn example() {}\n".to_vec(), link.revision.clone());
    let diagnostics: crate::mode::runtime::Diagnostics =
        vec!["Literal preparation warning".into()].into();
    let view = SourceView::from_prepared_resource(
        &link,
        &pere_lang::modes::RUST_MODE,
        (100, 30),
        resource,
        pere_lang::modes::RUST_MODE.create_runtime(&path, &crate::test_fixtures::catalog()),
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
