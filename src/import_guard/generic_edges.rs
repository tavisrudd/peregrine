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

#[test]
fn navigation_and_frontend_do_not_name_document_origins() {
    for path in ["src/navigation_target.rs", "src/frontend/transport.rs"] {
        let source = sources().iter().find(|(name, _)| *name == path).unwrap();
        let edges = crate_edges(source.0, source.1);
        assert!(!edges.contains("document::origins::Origin"), "{path}");
        assert!(!edges.contains("document::origins::Snapshot"), "{path}");
    }
    let edges = crate_edges(
        "src/navigation_target.rs",
        "let _: crate::document::origins::Origin; let _: crate::document::origins::Snapshot;",
    );
    assert!(edges.contains("document::origins::Origin"));
    assert!(edges.contains("document::origins::Snapshot"));
}
