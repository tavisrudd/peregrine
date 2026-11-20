//! Generic ownership boundaries removed by C1356.

use super::crate_edges;
use crate::test_fixtures::sources;

#[test]
fn position_does_not_name_document_affinity() {
    let source = sources()
        .iter()
        .find(|(path, _)| *path == "src/position.rs")
        .expect("position source exists");
    assert!(!crate_edges(source.0, source.1).contains("document::Affinity"));
    assert!(
        crate_edges("src/position.rs", "let _: crate::document::Affinity;")
            .contains("document::Affinity")
    );
}
