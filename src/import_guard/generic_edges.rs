//! Generic ownership boundaries removed by C1356.

use super::{crate_edges, import_form_problems};
use crate::test_fixtures::sources;

fn boundary_problems(path: &str, source: &str) -> Vec<String> {
    let mut problems = import_form_problems(path, source);
    let roots: &[&str] = match path {
        // The scanner resolves relative paths from the file module; the bare
        // structure root also catches a nested module stepping out twice.
        "src/document/actions.rs"
        | "src/document/literals.rs"
        | "src/document/generated_records.rs" => &[
            "org_scan",
            "render",
            "tui",
            "mode",
            "document::structure",
            "document::capabilities",
            "document::OrgCapabilities",
            "document::OutlineDocument",
            "structure",
        ],
        "src/paths.rs"
        | "src/position.rs"
        | "src/navigation_target.rs"
        | "src/frontend/transport.rs" => &["mode", "org_scan", "render", "document"],
        "src/tui/source_view/highlight.rs" => &["render"],
        "src/tui/source_view.rs" => &["render", "target_selection"],
        "src/source_outline.rs" => &["render", "org_scan", "target_selection"],
        _ => return problems,
    };
    for edge in crate_edges(path, source) {
        let allowed = match path {
            "src/position.rs" => edge == "document::PreparedPosition",
            "src/navigation_target.rs" => matches!(
                edge.as_str(),
                "document::PreparedPosition" | "document::OutlineDocument"
            ),
            _ => false,
        };
        let producer = path == "src/document/generated_records.rs"
            && (edge == "document::generated" || edge.starts_with("document::generated::"));
        if !allowed
            && (producer
                || roots
                    .iter()
                    .any(|root| edge == *root || edge.starts_with(&format!("{root}::"))))
        {
            problems.push(format!("{path} names forbidden edge {edge}"));
        }
    }
    problems
}

#[test]
fn removed_generic_edges_stay_removed() {
    for path in [
        "src/document/actions.rs",
        "src/document/literals.rs",
        "src/document/generated_records.rs",
        "src/paths.rs",
        "src/position.rs",
        "src/navigation_target.rs",
        "src/frontend/transport.rs",
        "src/tui/source_view/highlight.rs",
        "src/tui/source_view.rs",
        "src/source_outline.rs",
    ] {
        let source = sources().iter().find(|(name, _)| *name == path).unwrap();
        let problems = boundary_problems(path, source.1);
        assert!(problems.is_empty(), "{}", problems.join("\n"));
    }
}

#[test]
fn rejects_original_edges_and_indirect_import_forms() {
    for (path, source) in [
        (
            "src/document/literals.rs",
            "use super::structure::TitleSpan;",
        ),
        (
            "src/document/literals.rs",
            "use super::super::structure::TitleSpan;",
        ),
        (
            "src/document/actions.rs",
            "use super::capabilities::OrgCapabilities;",
        ),
        ("src/document/actions.rs", "use super::OutlineDocument;"),
        (
            "src/document/generated_records.rs",
            "use super::generated::Region;",
        ),
        (
            "src/document/generated_records.rs",
            "use crate::org_scan::FoldFacts;",
        ),
        (
            "src/document/generated_records.rs",
            "use crate::render::Drawn;",
        ),
        ("src/document/generated_records.rs", "use crate::tui::App;"),
        (
            "src/document/generated_records.rs",
            "use crate::mode::runtime::ModeRuntime;",
        ),
        ("src/position.rs", "let _: crate::document::Affinity;"),
        (
            "src/navigation_target.rs",
            "let _: crate::document::origins::Origin;",
        ),
        (
            "src/frontend/transport.rs",
            "let _: crate::document::origins::Snapshot;",
        ),
        ("src/paths.rs", "use crate::org_scan::org_id_in_file;"),
        ("src/paths.rs", "crate::mode::org_source_globs_in();"),
        (
            "src/tui/source_view/highlight.rs",
            "crate::render::syntax_theme_colours",
        ),
        (
            "src/tui/source_view/highlight.rs",
            "crate::render::singular_syntax::find_extra_syntax",
        ),
        ("src/tui/source_view.rs", "crate::render::glyph_len"),
        ("src/tui/source_view.rs", "crate::render::bare_url_len"),
        ("src/tui/source_view.rs", "crate::render::org_link_close"),
        (
            "src/tui/source_view.rs",
            "crate::target_selection::select_symbol",
        ),
        (
            "src/tui/source_view.rs",
            "crate::target_selection::select_bounded_symbol",
        ),
        (
            "src/tui/source_view/highlight.rs",
            "use crate::render; render::syntax_theme_colours;",
        ),
        (
            "src/tui/source_view/highlight.rs",
            "use crate::render::*; syntax_theme_colours;",
        ),
        (
            "src/tui/source_view/highlight.rs",
            "use crate::render as r; r::syntax_theme_colours;",
        ),
        (
            "src/navigation_target.rs",
            "use crate::document::origins; origins::Origin;",
        ),
        (
            "src/frontend/transport.rs",
            "use crate::document::origins::*; Snapshot;",
        ),
        (
            "src/position.rs",
            "use crate::document; document::Affinity;",
        ),
        (
            "src/position.rs",
            "use crate::{self as root}; root::document::Affinity;",
        ),
        (
            "src/tui/source_view.rs",
            "use crate::render; render::bare_url_len;",
        ),
        (
            "src/tui/source_view.rs",
            "use crate::target_selection as t; t::select_symbol;",
        ),
    ] {
        assert!(
            !boundary_problems(path, source).is_empty(),
            "missed {path}: {source}"
        );
    }
    for (path, source) in [
        ("src/position.rs", "use crate::document::PreparedPosition;"),
        (
            "src/navigation_target.rs",
            "use crate::document::{PreparedPosition, OutlineDocument};",
        ),
    ] {
        assert!(
            boundary_problems(path, source).is_empty(),
            "rejected {path}: {source}"
        );
    }
}
