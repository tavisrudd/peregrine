//! Generic ownership boundaries removed by C1356.

use super::{crate_edges, import_form_problems, import_form_problems_with, parse_tree};
use crate::test_fixtures::{is_test_only_source, production_code, sources};
use regex::Regex;
use tree_sitter::Parser;
use tree_sitter_rust::LANGUAGE;

// C1358 moves this set to pere-buffer. Directory entries include new children.
const GENERIC: &[&str] = &[
    "src/resource.rs",
    "src/resource/",
    "src/loading.rs",
    "src/loading/",
    "src/paths.rs",
    "src/file_link.rs",
    "src/position.rs",
    "src/search_pattern.rs",
    "src/search_pattern/",
    "src/navigation_target.rs",
    "src/frontend.rs",
    "src/frontend/",
    "src/producer.rs",
    "src/input_safety.rs",
    "src/folds.rs",
    "src/document/prepared_text.rs",
    "src/document/origins.rs",
    "src/document/literals.rs",
    "src/document/generated_records.rs",
    "src/document/index.rs",
    "src/document/actions.rs",
    "src/document/diagnostics.rs",
];
const SERVICES: &[&str] = &[
    "worker",
    "wake",
    "event_trace",
    "platform",
    "faces",
    "command_name",
];
// No outstanding edges. Each future entry requires its owning card.
const DEBT: &[(&str, &str)] = &[];

fn generic_member(path: &str) -> bool {
    GENERIC
        .iter()
        .any(|entry| path == *entry || (entry.ends_with('/') && path.starts_with(entry)))
}

fn generic_edge(edge: &str) -> bool {
    if SERVICES.iter().any(|root| {
        edge == *root
            || edge
                .strip_prefix(root)
                .is_some_and(|tail| tail.starts_with("::"))
    }) {
        return true;
    }
    GENERIC
        .iter()
        .filter(|entry| entry.ends_with(".rs"))
        .any(|entry| {
            let module = entry
                .trim_start_matches("src/")
                .trim_end_matches(".rs")
                .replace('/', "::");
            edge == module
                || edge
                    .strip_prefix(&module)
                    .is_some_and(|tail| tail.starts_with("::"))
        })
        || GENERIC
            .iter()
            .filter(|entry| entry.ends_with('/'))
            .any(|entry| {
                let module = entry
                    .trim_start_matches("src/")
                    .trim_end_matches('/')
                    .replace('/', "::");
                edge == module
                    || edge
                        .strip_prefix(&module)
                        .is_some_and(|tail| tail.starts_with("::"))
            })
}

fn neutral_problems(path: &str, source: &str) -> Vec<String> {
    let test_attribute = Regex::new(r"^#\s*\[\s*cfg\s*\(\s*test\s*\)\s*\]$").unwrap();
    let path_attribute = Regex::new(r"\bpath\s*=").unwrap();
    let mut test_ranges = Vec::new();
    let mut problems = import_form_problems_with(path, source, |node, code, problems| {
        let mut previous = node.prev_named_sibling();
        let mut test_only = false;
        let mut overridden = false;
        while let Some(attribute) = previous.filter(|item| item.kind() == "attribute_item") {
            let text = &code[attribute.byte_range()];
            test_only |= test_attribute.is_match(text);
            overridden |= path_attribute.is_match(text);
            previous = attribute.prev_named_sibling();
        }
        if test_only {
            test_ranges.push(node.byte_range());
            return true;
        }
        if node.kind() != "mod_item" {
            return false;
        }
        let name = node
            .child_by_field_name("name")
            .and_then(|name| name.utf8_text(code.as_bytes()).ok())
            .unwrap_or("");
        let directory = path
            .strip_suffix("/mod.rs")
            .unwrap_or_else(|| path.strip_suffix(".rs").unwrap_or(path));
        let candidates = [
            format!("{directory}/{name}.rs"),
            format!("{directory}/{name}/mod.rs"),
        ];
        let admitted = !overridden
            && node.child_by_field_name("body").is_none()
            && candidates.iter().any(|candidate| {
                generic_member(candidate)
                    && !is_test_only_source(candidate)
                    && sources().iter().any(|(source, _)| *source == candidate)
            });
        if !admitted {
            problems.push(format!("{path} contains an unguarded child module {name}"));
        }
        false
    });
    let mut code = production_code(source).into_bytes();
    for range in test_ranges {
        for byte in &mut code[range] {
            if *byte != b'\n' && *byte != b'\r' {
                *byte = b' ';
            }
        }
    }
    let code = String::from_utf8(code).expect("test items replaced with spaces");
    let mut edges = crate_edges(path, &code);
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
        if !generic_edge(&edge) && !DEBT.contains(&(path, edge.as_str())) {
            problems.push(format!("{path} names unallowed edge {edge}"));
        }
    }
    problems
}

fn boundary_problems(path: &str, source: &str) -> Vec<String> {
    if generic_member(path) {
        return neutral_problems(path, source);
    }
    let mut problems = import_form_problems(path, source);
    let roots: &[&str] = match path {
        "src/tui/source_view/highlight.rs" => &["render"],
        "src/tui/source_view.rs" => &["render", "target_selection"],
        "src/source_outline.rs" => &["render", "org_scan", "target_selection"],
        _ => return problems,
    };
    for edge in crate_edges(path, source) {
        if roots
            .iter()
            .any(|root| edge == *root || edge.starts_with(&format!("{root}::")))
        {
            problems.push(format!("{path} names forbidden edge {edge}"));
        }
    }
    problems
}

fn viewer_org_problems(path: &str, source: &str) -> Vec<String> {
    let code = production_code(source);
    let forbidden = Regex::new(
        r"(?x) \b(?:structure|published_structure|todo_keywords|fold_facts|conversion_facts|card_metadata|org_structure|org_published_structure|org_todo_keywords|org_fold_facts|org_conversion_facts)\b | \bOrgFactsAccess\b | \bstructure\s*::\s*(?:Heading|copy_text)\b | \bstructure\s+as\s+\w+",
    ).unwrap();
    let mut problems: Vec<String> = forbidden
        .find_iter(&code)
        .map(|found| format!("{path} names Org fact access {}", found.as_str()))
        .collect();
    for edge in crate_edges(path, source) {
        if matches!(edge.as_str(), "document::*" | "render::*")
            || edge == "document::structure"
            || edge.starts_with("document::structure::")
        {
            problems.push(format!("{path} names forbidden edge {edge}"));
        }
    }
    problems
}

// Inspect declarations, not their callers: a renamed method or type alias
// must not turn an Org record into a viewer-facing answer.
fn org_surface_problems(path: &str, source: &str) -> Vec<String> {
    let code = production_code(source);
    let mut parser = Parser::new();
    parser
        .set_language(&LANGUAGE.into())
        .expect("Rust grammar loads");
    let tree = parser.parse(&code, None).expect("Rust source parses");
    let facts = Regex::new(
        r"\b(?:Heading|SourceFacts|FoldFacts|CardMetadata|LinkBase|TodoKeywords|OrgPreparedFacts)\b|\bconversion\s*::\s*Facts\b",
    )
    .unwrap();
    // Private aliases are not exposed by themselves, but must be resolved
    // when an exported signature uses them.
    let mut alias_targets = Vec::new();
    let mut declarations = vec![tree.root_node()];
    while let Some(node) = declarations.pop() {
        let mut cursor = node.walk();
        declarations.extend(node.named_children(&mut cursor));
        let text = &code[node.start_byte()..node.end_byte()];
        if node.kind() == "use_as_clause" {
            if let Some((target, alias)) = text.rsplit_once(" as ") {
                alias_targets.push((alias.trim(), target));
            }
        } else if node.kind() == "type_item"
            && let Some(name) = node.child_by_field_name("name")
            && let Some((_, target)) = text.split_once('=')
        {
            alias_targets.push((&code[name.start_byte()..name.end_byte()], target));
        }
    }
    let mut aliases: Vec<&str> = Vec::new();
    loop {
        let previous = aliases.len();
        for &(alias, target) in &alias_targets {
            if !aliases.contains(&alias)
                && (facts.is_match(target)
                    || target
                        .split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
                        .any(|word| aliases.contains(&word)))
            {
                aliases.push(alias);
            }
        }
        if aliases.len() == previous {
            break;
        }
    }
    let exported = Regex::new(r"\bpub\s*(?:\(\s*crate\s*\)|\(\s*in\s+crate\s*\)|\s)").unwrap();
    let root_super = Regex::new(r"\bpub\s*\(\s*super\s*\)").unwrap();
    let visible = |text: &str| {
        exported.is_match(text)
            || (!path.trim_start_matches("src/").contains('/') && root_super.is_match(text))
    };
    let mut problems = Vec::new();
    let mut pending = vec![tree.root_node()];
    while let Some(node) = pending.pop() {
        let mut cursor = node.walk();
        pending.extend(node.named_children(&mut cursor));
        let kind = node.kind();
        if !matches!(
            kind,
            "function_item"
                | "function_signature_item"
                | "type_item"
                | "use_declaration"
                | "field_declaration"
                | "ordered_field_declaration_list"
        ) {
            continue;
        }
        let text = &code[node.start_byte()..node.end_byte()];
        if kind == "ordered_field_declaration_list" {
            let mut fields = node.walk();
            for field in node.children_by_field_name("type", &mut fields) {
                let Some(visibility) = field
                    .prev_named_sibling()
                    .filter(|n| n.kind() == "visibility_modifier")
                else {
                    continue;
                };
                let field_type = &code[field.start_byte()..field.end_byte()];
                if visible(&code[visibility.start_byte()..visibility.end_byte()])
                    && (facts.is_match(field_type)
                        || field_type
                            .split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
                            .any(|word| aliases.contains(&word)))
                {
                    problems.push(format!(
                        "{path} exposes Org facts in tuple field {field_type}"
                    ));
                }
            }
            continue;
        }
        let deref_target = kind == "type_item"
            && node.parent().and_then(|p| p.parent()).is_some_and(|p| {
                p.kind() == "impl_item"
                    && p.child_by_field_name("trait").is_some_and(|t| {
                        let name = &code[t.start_byte()..t.end_byte()];
                        name.ends_with("Deref") || name.ends_with("DerefMut")
                    })
            });
        let public = deref_target
            || visible(text)
            || (matches!(kind, "function_item" | "function_signature_item")
                && node.parent().and_then(|p| p.parent()).is_some_and(|p| {
                    p.kind() == "trait_item" && visible(&code[p.start_byte()..p.end_byte()])
                }));
        if !public {
            continue;
        }
        if kind == "use_declaration" && text.contains("structure") {
            problems.push(format!("{path} re-exports Org structure: {text}"));
        }
        let signature = if kind == "type_item" {
            node.child_by_field_name("type")
                .map(|target| &code[target.start_byte()..target.end_byte()])
                .unwrap_or_else(|| text.split_once('=').map_or("", |(_, target)| target))
        } else {
            node.child_by_field_name("body")
                .map_or(text, |body| &code[node.start_byte()..body.start_byte()])
        };
        if !facts.is_match(signature)
            && !signature
                .split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
                .any(|word| aliases.contains(&word))
        {
            continue;
        }
        let name = node
            .child_by_field_name("name")
            .map(|name| &code[name.start_byte()..name.end_byte()])
            .unwrap_or("");
        let owner = node
            .parent()
            .and_then(|parent| parent.parent())
            .and_then(|item| {
                item.child_by_field_name("type")
                    .or_else(|| item.child_by_field_name("name"))
            })
            .map(|item| &code[item.start_byte()..item.end_byte()]);
        let allowed = matches!(
            (path, owner, name),
            (
                "src/document.rs",
                Some("OutlineDocument"),
                "conversion_facts"
                    | "fold_facts"
                    | "published_structure"
                    | "structure"
                    | "todo_keywords",
            ) | (
                "src/document/structure.rs",
                Some("SourceFacts"),
                "card_metadata" | "link_base" | "headings_in_range" | "todo" | "headings" | "folds"
            ) | (
                "src/document/mode.rs",
                Some("Document"),
                "card_metadata" | "link_base"
            ) | ("src/render.rs", Some("RenderInput"), "todo")
                | (
                    "src/render.rs",
                    _,
                    "visible_source_with_rules" | "render_view_with_source_highlighting",
                )
        );
        if !allowed {
            problems.push(format!("{path} exposes Org facts in {signature}"));
        }
    }
    problems
}

#[test]
fn viewer_and_neutral_interface_cannot_reach_org_facts() {
    for (path, source) in sources() {
        if (*path == "src/tui.rs" || path.starts_with("src/tui/")) && !is_test_only_source(path) {
            let problems = viewer_org_problems(path, source);
            assert!(problems.is_empty(), "{}", problems.join("\n"));
        }
    }
    for source in [
        "doc.structure();",
        "doc.todo_keywords();",
        "doc.card_metadata();",
        "doc.fold_facts();",
        "doc.published_structure();",
        "doc.conversion_facts();",
        "doc.org_structure();",
        "let get = OutlineDocument::todo_keywords;",
        "invoke!(doc, structure);",
        "OutlineDocument::structure(doc);",
        "use crate::document::OrgFactsAccess as _;",
        "use crate::document::{structure as s}; let _: s::Heading;",
        "use crate::document::structure::{Heading as H};",
        "crate::document::structure::copy_text(text, check);",
    ] {
        assert!(
            !viewer_org_problems("src/tui/example.rs", source).is_empty(),
            "missed {source}"
        );
    }
    for source in [
        "use crate::document::OutlineView;",
        "doc.outline();",
        "doc.is_card();",
    ] {
        assert!(
            viewer_org_problems("src/tui/example.rs", source).is_empty(),
            "rejected {source}"
        );
    }
    for (path, source) in sources() {
        if !(*path == "src/tui.rs" || path.starts_with("src/tui/")) && !is_test_only_source(path) {
            let problems = org_surface_problems(path, source);
            assert!(problems.is_empty(), "{}", problems.join("\n"));
        }
    }
    for (path, source) in [
        (
            "src/document.rs",
            "pub(crate) type ReviewHeading = structure::Heading;",
        ),
        (
            "src/document.rs",
            "pub(crate) fn renamed(&self) -> &structure::Heading { todo!() }",
        ),
        (
            "src/render.rs",
            "pub(crate) fn renamed() -> &'static SourceFacts { todo!() }",
        ),
        (
            "src/document.rs",
            "use crate::document::structure::Heading as Hidden; pub(crate) fn renamed() -> &'static Hidden { todo!() }",
        ),
        ("src/document.rs", "pub(crate) use structure::Heading;"),
        (
            "src/document.rs",
            "impl Deref for OutlineView<'_> { type Target = structure::Heading; fn deref(&self) -> &Self::Target { todo!() } }",
        ),
        (
            "src/document.rs",
            "pub(crate) struct Review(pub(crate) structure::Heading);",
        ),
        (
            "src/headless.rs",
            "pub(crate) fn renamed() -> &'static SourceFacts { todo!() }",
        ),
        (
            "src/document.rs",
            "struct Other; impl Other { pub(crate) fn structure(&self) -> &SourceFacts { todo!() } }",
        ),
        (
            "src/document.rs",
            "type Hidden = structure::Heading; pub(crate) fn renamed() -> &'static Hidden { todo!() }",
        ),
    ] {
        assert!(
            !org_surface_problems(path, source).is_empty(),
            "missed {source}"
        );
    }
    assert!(
        !viewer_org_problems(
            "src/tui/example.rs",
            "use crate::document::*; OutlineDocument::org_todo_keywords(doc);"
        )
        .is_empty()
    );
    assert!(!viewer_org_problems("src/tui/example.rs", "use crate::render::*;").is_empty());
    assert!(org_surface_problems("src/document.rs", "type Heading = (usize, String);").is_empty());
    assert!(
        org_surface_problems(
            "src/document.rs",
            "pub(crate) struct Fine(pub(crate) usize, structure::Heading);"
        )
        .is_empty()
    );
}

#[test]
fn removed_generic_edges_stay_removed() {
    for (path, source) in sources() {
        if (generic_member(path)
            || matches!(
                *path,
                "src/tui/source_view/highlight.rs"
                    | "src/tui/source_view.rs"
                    | "src/source_outline.rs"
            ))
            && !is_test_only_source(path)
        {
            let problems = boundary_problems(path, source);
            assert!(problems.is_empty(), "{}", problems.join("\n"));
        }
    }
}

#[test]
fn rejects_original_edges_and_indirect_import_forms() {
    for (path, source) in [
        ("src/resource/new.rs", "use crate::render::Drawn;"),
        ("src/resource/new.rs", "use crate::query as q;"),
        ("src/frontend/protocol.rs", "use crate::mode::Thing;"),
        ("src/search_pattern/syntax.rs", "use crate::tui::App;"),
        ("src/frontend.rs", "#[path = \"protocol.rs\"] mod protocol;"),
        ("src/frontend.rs", "mod protocol {}"),
        (
            "src/frontend.rs",
            "#[cfg_attr(unix, path = \"protocol.rs\")] mod protocol;",
        ),
        (
            "src/navigation_target.rs",
            "use crate::document::OutlineDocument;",
        ),
        ("src/position.rs", "use crate::document::PreparedPosition;"),
        (
            "src/document/prepared_text.rs",
            "use crate::document::structure::SourceFacts;",
        ),
        ("src/document/prepared_text.rs", "use crate::render::Drawn;"),
        (
            "src/document/prepared_text.rs",
            concat!("use crate::mode::runtime::", "Diagnostics;"),
        ),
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
            "src/document/prepared_text.rs",
            "use crate::mode::SourceFace;",
        ),
        (
            "src/document/literals.rs",
            "mod helper; use helper::OrgThing;",
        ),
        ("src/document/literals.rs", "#[path = \"org.rs\"] mod org;"),
        ("src/document/literals.rs", "#[cfg(not(test))] mod helper;"),
        (
            "src/document/literals.rs",
            "#[cfg(test)] fn test() {} mod helper;",
        ),
        (
            "src/document/literals.rs",
            "mod helper; pub(crate) use helper::OrgThing;",
        ),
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
        ("src/document/literals.rs", "type Leak = self::Anything;"),
        (
            "src/navigation_target.rs",
            "let _: crate::document::origins::Origin;",
        ),
        (
            "src/frontend/transport.rs",
            "let _: crate::document::origins::Snapshot;",
        ),
        (
            "src/navigation_target.rs",
            "use crate::document::origins; origins::Origin;",
        ),
        (
            "src/paths.rs",
            "#[cfg(test)] use crate::test_fixtures::CATALOG;",
        ),
        (
            "src/paths.rs",
            "#[cfg(test)] fn check() { crate::tui::App; }",
        ),
        ("src/frontend.rs", "mod protocol;"),
        ("src/search_pattern.rs", "mod syntax;"),
        (
            "src/document/actions.rs",
            "use crate::document::prepared_text::Projection; use crate::worker::WorkerPermit;",
        ),
        ("src/document/literals.rs", "use std::ops::Range;"),
        (
            "src/document/origins.rs",
            "#[cfg(test)] mod whole_host_tests;",
        ),
        ("src/document/diagnostics.rs", "#[cfg(test)] mod tests;"),
        (
            "src/document/literals.rs",
            "#[cfg(test)] #[path = \"helper.rs\"] mod helper;",
        ),
    ] {
        assert!(
            boundary_problems(path, source).is_empty(),
            "rejected {path}: {source}"
        );
    }
}
