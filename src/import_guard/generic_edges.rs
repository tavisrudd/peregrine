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

#[test]
fn paths_do_not_name_org_owners() {
    let source = sources()
        .iter()
        .find(|(path, _)| *path == "src/paths.rs")
        .unwrap();
    let edges = crate_edges(source.0, source.1);
    for root in ["mode", "org_scan", "render"] {
        assert!(
            !edges
                .iter()
                .any(|edge| edge == root || edge.starts_with(&format!("{root}::"))),
            "{root}: {edges:?}"
        );
    }
    assert!(
        crate_edges("src/paths.rs", "let _ = crate::mode::org_source_globs_in;")
            .contains("mode::org_source_globs_in")
    );
}

#[test]
fn source_highlighter_does_not_name_renderer_theme() {
    let source = sources()
        .iter()
        .find(|(path, _)| *path == "src/tui/source_view/highlight.rs")
        .unwrap();
    assert!(!crate_edges(source.0, source.1).contains("render::syntax_theme_colours"));
    assert!(
        crate_edges(
            "src/tui/source_view/highlight.rs",
            "crate::render::syntax_theme_colours"
        )
        .contains("render::syntax_theme_colours")
    );
}

#[test]
fn source_highlighter_does_not_name_renderer_syntax() {
    let source = sources()
        .iter()
        .find(|(path, _)| *path == "src/tui/source_view/highlight.rs")
        .unwrap();
    assert!(
        !crate_edges(source.0, source.1).contains("render::singular_syntax::find_extra_syntax")
    );
    assert!(
        crate_edges(
            "src/tui/source_view/highlight.rs",
            "crate::render::singular_syntax::find_extra_syntax"
        )
        .contains("render::singular_syntax::find_extra_syntax")
    );
}

#[test]
fn source_view_does_not_name_renderer_link_syntax() {
    let source = sources()
        .iter()
        .find(|(path, _)| *path == "src/tui/source_view.rs")
        .unwrap();
    let edges = crate_edges(source.0, source.1);
    for name in ["bare_url_len", "org_link_close"] {
        let edge = format!("render::{name}");
        assert!(!edges.contains(&edge));
        assert!(crate_edges("src/tui/source_view.rs", &format!("crate::{edge}")).contains(&edge));
    }
}

#[test]
fn source_selection_does_not_name_org_target_selection() {
    let files = sources();
    let view = files
        .iter()
        .find(|(path, _)| *path == "src/tui/source_view.rs")
        .unwrap();
    let edges = crate_edges(view.0, view.1);
    for name in ["select_symbol", "select_bounded_symbol"] {
        let edge = format!("target_selection::{name}");
        assert!(!edges.contains(&edge));
        assert!(crate_edges("src/tui/source_view.rs", &format!("crate::{edge}")).contains(&edge));
    }
    let outline = files
        .iter()
        .find(|(path, _)| *path == "src/source_outline.rs")
        .unwrap();
    let edges = crate_edges(outline.0, outline.1);
    for root in ["target_selection", "org_scan", "render"] {
        assert!(
            !edges
                .iter()
                .any(|edge| edge == root || edge.starts_with(&format!("{root}::")))
        );
    }
}
