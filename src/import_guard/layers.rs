//! The workspace crates' layer order: a crate depends only on crates in
//! lower layers, so the graph stays acyclic and an edit to an upper crate
//! never rebuilds a lower one. `pere-core` is the lowest crate above the
//! leaves; `pere-runtime` depends on it for command names, and `pere-syntax`
//! (the language engines) on the runtime for worker permits. `pere-lang`
//! (the language modes), `pere-modes` (the base modes) and the test-only
//! `pere-sample-mode` sit on
//! `pere-syntax`; the application reaches them only as development
//! dependencies, and the binary lists their packages.

use super::{crate_edges, import_form_problems, tui_edges};
use crate::test_fixtures::{
    is_test_only_source, manifest_dependencies, manifest_package, production_code, sources,
    workspace_dependencies, workspace_manifests,
};
use regex::Regex;
use std::collections::BTreeSet;

/// The workspace packages, lowest layer first. A package's dependencies of
/// every kind (normal, development, build, per target) on another workspace
/// package must name one in a strictly lower layer.
const LAYERS: &[&[&str]] = &[
    &[
        "pere-text",
        "pere-render",
        "pere-input",
        "pere-test-support",
    ],
    &["pere-core"],
    &["pere-runtime"],
    &["pere-ext", "pere-syntax"],
    &["pere-lang", "pere-modes", "pere-sample-mode"],
    &["peregrine"],
    &["pere-bin"],
];

fn layer(package: &str) -> Option<usize> {
    LAYERS.iter().position(|layer| layer.contains(&package))
}

/// One message per manifest that is missing from [`LAYERS`] and per
/// dependency on a workspace package in the same or a higher layer.
fn layer_problems(manifests: &[(&str, &str)], workspace: &toml::Table) -> Vec<String> {
    let mut problems = Vec::new();
    for (manifest, text) in manifests {
        let Some(name) = manifest_package(manifest, text) else {
            continue;
        };
        let Some(own) = layer(&name) else {
            problems.push(format!("{manifest}: {name} has no layer in LAYERS"));
            continue;
        };
        for dependency in manifest_dependencies(manifest, text, workspace) {
            if let Some(other) = layer(&dependency.package)
                && other >= own
            {
                problems.push(format!(
                    "{manifest}: {name} depends on {}, which is not in a lower layer",
                    dependency.package
                ));
            }
        }
    }
    problems
}

#[cfg_attr(
    pere_embed_test_corpus,
    ignore = "manifest scans require the build checkout"
)]
#[test]
fn workspace_crates_depend_only_on_lower_layers() {
    let manifests = workspace_manifests();
    assert_eq!(manifests[0].0, "Cargo.toml");
    let workspace = workspace_dependencies(&manifests[0].1);
    assert!(
        manifests
            .iter()
            .any(|(path, _)| path == "crates/pere-core/Cargo.toml"),
        "{manifests:?}"
    );
    let manifests: Vec<_> = manifests
        .iter()
        .map(|(path, text)| (path.as_str(), text.as_str()))
        .collect();
    let problems = layer_problems(&manifests, &workspace);
    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
}

#[test]
fn an_edge_to_an_equal_or_higher_layer_fails() {
    let none = toml::Table::new();
    let manifest = |name: &str, table: &str, dependency: &str| {
        format!("[package]\nname = \"{name}\"\n[{table}]\n{dependency} = {{ path = \"../x\" }}\n")
    };
    for (name, table, dependency) in [
        ("pere-core", "dependencies", "pere-runtime"),
        ("pere-text", "dev-dependencies", "pere-core"),
        ("pere-runtime", "build-dependencies", "peregrine"),
        ("pere-render", "dependencies", "pere-input"),
    ] {
        let text = manifest(name, table, dependency);
        assert_eq!(layer_problems(&[("m", &text)], &none).len(), 1, "{text}");
    }
    let renamed = "[package]\nname = \"pere-core\"\n\
                   [target.'cfg(unix)'.dependencies]\nrt = { package = \"pere-runtime\", path = \"../r\" }\n";
    assert_eq!(layer_problems(&[("m", renamed)], &none).len(), 1);
    // A leaf inheriting a workspace alias of pere-core.
    let workspace = workspace_dependencies(
        "[workspace.dependencies]\ncore_api = { package = \"pere-core\", path = \"crates/pere-core\" }\n",
    );
    let inherited = "[package]\nname = \"pere-text\"\n[dependencies]\ncore_api.workspace = true\n";
    assert_eq!(layer_problems(&[("m", inherited)], &workspace).len(), 1);
    let unknown = "[package]\nname = \"pere-new\"\n";
    assert_eq!(layer_problems(&[("m", unknown)], &none).len(), 1);
    for (name, dependency) in [
        ("pere-runtime", "pere-core"),
        ("pere-core", "pere-render"),
        ("peregrine", "pere-runtime"),
    ] {
        let text = manifest(name, "dependencies", dependency);
        assert!(layer_problems(&[("m", &text)], &none).is_empty(), "{text}");
    }
}

// Org modules must not depend on the viewer lookup. C1308 will move the
// capability keys and runtime out of mode; these are the only temporary
// imports from mode in the new lookup module.
const ORG_MODULES: &[&str] = &[
    "src/commit_outline.rs",
    "src/document.rs",
    "src/document/",
    "src/folds.rs",
    "src/latex.rs",
    "src/mode/runtime.rs",
    "src/org_node.rs",
    "src/org_scan.rs",
    "src/org_scan/",
    "src/paths.rs",
    "src/query.rs",
    "src/query/",
    "src/render.rs",
    "src/render/",
    "src/resource.rs",
    "src/target_selection.rs",
];
const ORG_LOOKUP_MODE_DEBT: &[&str] = &[
    "runtime::Preparation",
    "runtime::Runtime",
    "Document",
    "Elements",
    "KeywordFaces",
];

fn org_lookup_problems(path: &str, text: &str) -> Vec<String> {
    if is_test_only_source(path)
        || !ORG_MODULES
            .iter()
            .any(|module| path == *module || (module.ends_with('/') && path.starts_with(module)))
    {
        return Vec::new();
    }
    let code = production_code(text);
    let mut problems = import_form_problems(path, &code);
    if Regex::new(r"\bModeCapabilities\b").unwrap().is_match(&code) {
        problems.push(format!("{path} names the viewer lookup"));
    }
    let crate_edges = crate_edges(path, &code);
    for edge in ["mode::*", "mode::ModeCapabilities"] {
        if crate_edges.contains(edge) {
            problems.push(format!("{path} names viewer lookup through {edge}"));
        }
    }
    if path == "src/document/capabilities.rs" {
        let edges: BTreeSet<_> = crate_edges
            .into_iter()
            .filter_map(|edge| {
                if edge == "mode" {
                    Some("self".to_owned())
                } else {
                    edge.strip_prefix("mode::").map(str::to_owned)
                }
            })
            .collect();
        let allowed: BTreeSet<_> = ORG_LOOKUP_MODE_DEBT
            .iter()
            .map(|item| (*item).to_owned())
            .collect();
        if edges != allowed {
            problems.push(format!(
                "{path} mode imports: {edges:?}; allowed: {allowed:?}"
            ));
        }
    }
    problems
}

#[test]
fn org_modules_do_not_name_viewer_lookup() {
    let problems: Vec<_> = sources()
        .iter()
        .flat_map(|(path, text)| org_lookup_problems(path, text))
        .collect();
    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
}

#[test]
fn org_guard_rejects_a_planted_viewer_lookup() {
    assert!(
        !org_lookup_problems(
            "src/document/generated.rs",
            "use crate::mode::ModeCapabilities as _;"
        )
        .is_empty()
    );
    assert!(
        !org_lookup_problems(
            "src/org_scan/id_lookup.rs",
            "use crate::mode::ModeCapabilities as _;"
        )
        .is_empty()
    );
}

#[test]
fn org_guard_rejects_grouped_and_aliased_mode_imports() {
    let original = include_str!("../document/capabilities.rs");
    assert!(org_lookup_problems("src/document/capabilities.rs", original).is_empty());
    for extra in [
        "use crate::{mode::Special};",
        "use crate::{mode as viewer_mode};",
        "use crate::mode as viewer_mode;",
        "use crate::{mode::{Special as Other}};",
        "use super::super::mode::Special;",
    ] {
        let source = format!("{original}\n{extra}\n");
        assert!(
            !org_lookup_problems("src/document/capabilities.rs", &source).is_empty(),
            "missed {extra}"
        );
    }
}

#[test]
fn org_guard_rejects_mode_glob() {
    for source in ["use crate::mode::*;", "use super::super::mode::*;"] {
        assert!(!org_lookup_problems("src/render/fused.rs", source).is_empty());
    }
    assert!(org_lookup_problems("src/render/fused.rs", "use super::mode::Local;").is_empty());
}

#[test]
fn org_guard_covers_latex() {
    assert!(
        !org_lookup_problems("src/latex.rs", "use crate::mode::ModeCapabilities as _;").is_empty()
    );
}

fn directory_boundary_problems(path: &str, text: &str) -> Vec<String> {
    if is_test_only_source(path)
        || !(path == "src/directory.rs"
            || path.starts_with("src/directory/")
            || [
                "src/entry_source.rs",
                "src/root_policy.rs",
                "src/retirement.rs",
                "src/retained.rs",
            ]
            .contains(&path))
    {
        return Vec::new();
    }
    let mut problems = import_form_problems(path, text);
    problems.extend(
        tui_edges(path, text)
            .into_iter()
            .map(|edge| format!("{path} names viewer {edge}")),
    );
    problems
}

#[test]
fn directory_and_entry_sources_stay_below_viewer() {
    let problems: Vec<_> = sources()
        .iter()
        .flat_map(|(path, text)| directory_boundary_problems(path, text))
        .collect();
    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
}

fn directory_viewer_boundary_problems(path: &str, source: &str) -> bool {
    if (path != "src/tui.rs" && !path.starts_with("src/tui/")) || is_test_only_source(path) {
        return false;
    }
    let code = production_code(source);
    let snapshot = Regex::new(
        r"impl\s+(?:crate::entry_source::)?EntrySnapshot\s+for\s+(?:(?:crate::)?directory::)?Facts\b",
    )
    .unwrap();
    let query = Regex::new(r"\b(?:struct|enum|type)\s+DirectoryQueryProjection\b").unwrap();
    snapshot.is_match(&code) || query.is_match(&code)
}

#[test]
fn directory_snapshot_implementation_stays_out_of_viewer() {
    for (path, source) in [
        (
            "src/tui/entry_view.rs",
            "impl EntrySnapshot for crate::directory::Facts {}",
        ),
        (
            "src/tui/entry_view.rs",
            "use crate::directory::Facts; impl EntrySnapshot for Facts {}",
        ),
        (
            "src/tui/other.rs",
            "impl EntrySnapshot for directory::Facts {}",
        ),
        ("src/tui/other.rs", "struct DirectoryQueryProjection {}"),
        ("src/tui.rs", "type DirectoryQueryProjection = ();"),
    ] {
        assert!(
            directory_viewer_boundary_problems(path, source),
            "missed {path}: {source}"
        );
    }
    assert!(!directory_viewer_boundary_problems(
        "src/tui/entry_view.rs",
        "fn f() { let _ = value.downcast_ref::<DirectoryQueryProjection>(); }"
    ));
    let problems: Vec<_> = sources()
        .iter()
        .filter_map(|(path, source)| {
            directory_viewer_boundary_problems(path, source).then_some(*path)
        })
        .collect();
    assert!(
        problems.is_empty(),
        "directory implementation in {problems:?}"
    );
}

#[test]
fn directory_boundary_rejects_viewer_import_forms() {
    for source in [
        "use crate::tui::Thing;",
        "use crate::{tui::Thing as Other, worker::WorkerJob};",
        "use super::super::tui::Thing;",
        "use crate as other;",
        "use crate::{self as other};",
        "pub(crate) use crate::tui::Thing;",
    ] {
        for path in [
            "src/directory/scan.rs",
            "src/entry_source.rs",
            "src/retained.rs",
        ] {
            assert!(
                !directory_boundary_problems(path, source).is_empty(),
                "missed {source}"
            );
        }
    }
}

#[test]
fn guarded_modules_reject_globs_and_module_aliases() {
    assert!(
        directory_boundary_problems("src/directory.rs", "fn f() { let _ = \"use crate::*;\"; }")
            .is_empty()
    );
    for (path, source) in [
        ("src/directory.rs", "use crate::*;"),
        ("src/directory.rs", "use /* comment */ crate :: *;"),
        ("src/directory.rs", "use super::*;"),
        ("src/directory/scan.rs", "use super::super::*;"),
    ] {
        assert!(
            !directory_boundary_problems(path, source).is_empty(),
            "missed {source}"
        );
    }
    for source in [
        "use crate::mode as m; use m::*;",
        "use crate::mode as /* comment */ m;",
        "use crate::mode; use mode::*;",
    ] {
        assert!(
            !org_lookup_problems("src/render/fused.rs", source).is_empty(),
            "missed {source}"
        );
    }
}
