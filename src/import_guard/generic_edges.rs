//! Generic ownership boundaries removed by C1356.

use super::{crate_edges, import_form_problems, parse_tree};
use crate::test_fixtures::{production_code, sources};
use regex::Regex;
use tree_sitter::Parser;
use tree_sitter_rust::LANGUAGE;

fn neutral_problems(path: &str, source: &str, allowed: &[&str]) -> Vec<String> {
    let mut problems = import_form_problems(path, source);
    let code = production_code(source);
    let mut parser = Parser::new();
    parser
        .set_language(&LANGUAGE.into())
        .expect("Rust grammar loads");
    let tree = parser.parse(&code, None).expect("Rust source parses");
    let mut pending = vec![tree.root_node()];
    while let Some(node) = pending.pop() {
        if node.kind() == "mod_item" && node.child_by_field_name("body").is_some() {
            problems.push(format!("{path} contains an inline module"));
        }
        let mut cursor = node.walk();
        pending.extend(node.named_children(&mut cursor));
    }
    let mut edges = crate_edges(path, source);
    let module = path
        .strip_prefix("src/")
        .unwrap_or(path)
        .trim_end_matches(".rs")
        .replace('/', "::");
    let self_path = Regex::new(r"\bself\s*::").unwrap();
    for found in self_path.find_iter(&code) {
        parse_tree(&code.as_bytes()[found.end()..], &module, &mut edges);
    }
    for edge in edges {
        if !allowed.contains(&edge.as_str()) {
            problems.push(format!("{path} names unallowed edge {edge}"));
        }
    }
    problems
}

fn boundary_problems(path: &str, source: &str) -> Vec<String> {
    match path {
        "src/document/prepared_text.rs" => {
            return neutral_problems(
                path,
                source,
                &[
                    "document::actions::PreparedActions",
                    "document::generated_records::Region",
                    "document::index::DocumentFacts",
                    "document::literals::Literals",
                    "document::origins::Origins",
                    "folds::StartupVisibility",
                    "mode::SourceFace",
                    "mode::runtime::Diagnostics",
                    "resource::SharedText",
                ],
            );
        }
        "src/document/origins.rs" => {
            return neutral_problems(
                path,
                source,
                &[
                    "position::Origin",
                    "position::Snapshot",
                    "resource::ResourceData",
                    "worker::WorkerPermit",
                ],
            );
        }
        "src/folds.rs" => return neutral_problems(path, source, &[]),
        "src/document/actions.rs" => {
            return neutral_problems(
                path,
                source,
                &["document::Projection", "worker::WorkerPermit"],
            );
        }
        "src/document/literals.rs"
        | "src/document/generated_records.rs"
        | "src/document/index.rs" => {
            return neutral_problems(path, source, &[]);
        }
        _ => {}
    }
    let mut problems = import_form_problems(path, source);
    let roots: &[&str] = match path {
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
        if !allowed
            && roots
                .iter()
                .any(|root| edge == *root || edge.starts_with(&format!("{root}::")))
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
        "src/document/prepared_text.rs",
        "src/document/origins.rs",
        "src/folds.rs",
        "src/document/index.rs",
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
            "src/document/prepared_text.rs",
            "use crate::document::structure::SourceFacts;",
        ),
        ("src/document/prepared_text.rs", "use crate::render::Drawn;"),
        (
            "src/document/prepared_text.rs",
            "use crate::mode::runtime::Runtime;",
        ),
        ("src/document/origins.rs", "use crate::org_scan::FoldFacts;"),
        ("src/folds.rs", "use crate::tui::App;"),
        (
            "src/document/prepared_text.rs",
            "use crate::document as d; d::structure::SourceFacts;",
        ),
        (
            "src/document/prepared_text.rs",
            "use super::structure::SourceFacts;",
        ),
        ("src/document/prepared_text.rs", "mod inner {}"),
        (
            "src/document/index.rs",
            "use super::super::org_scan::block_ranges;",
        ),
        ("src/document/index.rs", "mod inner {}"),
        (
            "src/document/literals.rs",
            "mod inner { use super::super::capabilities::OrgCapabilities; }",
        ),
        (
            "src/document/literals.rs",
            "mod inner { use super::super::OutlineDocument; }",
        ),
        (
            "src/document/generated_records.rs",
            "mod inner { use super::super::generated::Region; }",
        ),
        (
            "src/document/literals.rs",
            "use crate::document; type Leak = document::structure::TitleSpan;",
        ),
        (
            "src/document/generated_records.rs",
            "use crate::document; type Leak = document::generated::Region;",
        ),
        ("src/document/literals.rs", "type Leak = self::Anything;"),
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
        (
            "src/document/actions.rs",
            "use super::Projection; use crate::worker::WorkerPermit;",
        ),
        ("src/document/literals.rs", "use std::ops::Range;"),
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
