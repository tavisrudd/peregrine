//! Test-only guard for the routing of the context docs.
//!
//! Each `docs/context/*.org` file names the paths it covers on one
//! `#+routes:` line: space-separated repository-relative paths, where a
//! trailing `*` matches every path with that prefix. `AGENTS.md` and
//! `performance.org` route an agent to the doc of the area it changes, so a
//! source file that no doc claims is a file whose area has no doc to read.

use crate::test_fixtures::{fixture, org_files, sources, test_module_owner};

/// The live `AGENTS.md`, whose routing table must name every context doc.
const AGENTS_GUIDE: &[u8] = fixture!("AGENTS.md").1;

/// Every context doc, embedded so the test runs away from its checkout.
const CONTEXT_DOCS: &[(&str, &[u8])] = &[
    fixture!("docs/context/browser-demo.org"),
    fixture!("docs/context/resource-providers.org"),
    fixture!("docs/context/background-work.org"),
    fixture!("docs/context/cards.org"),
    fixture!("docs/context/drawing-and-input.org"),
    fixture!("docs/context/extensions.org"),
    fixture!("docs/context/file-info-and-external.org"),
    fixture!("docs/context/measurement.org"),
    fixture!("docs/context/navigation-and-pickers.org"),
    fixture!("docs/context/org-links.org"),
    fixture!("docs/context/render.org"),
    fixture!("docs/context/source-view.org"),
    fixture!("docs/context/ui-testing.org"),
];

/// The routes of one doc: the words after `#+routes:`.
fn routes_of(doc: &str) -> Vec<&str> {
    doc.lines()
        .filter_map(|line| line.strip_prefix("#+routes:"))
        .flat_map(str::split_whitespace)
        .collect()
}

fn route_matches(route: &str, path: &str) -> bool {
    match route.strip_suffix('*') {
        Some(prefix) => path.starts_with(prefix),
        None => route == path,
    }
}

/// The paths that no route matches.
fn unrouted<'a>(paths: impl Iterator<Item = &'a str>, routes: &[&str]) -> Vec<&'a str> {
    paths
        .filter(|path| !routes.iter().any(|route| route_matches(route, path)))
        .collect()
}

/// Each source file as the path a route must cover: a test module's file is
/// covered by the route of the production file that declares it.
fn routed_sources() -> impl Iterator<Item = &'static str> {
    sources()
        .iter()
        .map(|(path, _)| test_module_owner(path).unwrap_or(path))
}

fn all_routes() -> Vec<&'static str> {
    CONTEXT_DOCS
        .iter()
        .flat_map(|(_, bytes)| routes_of(std::str::from_utf8(bytes).unwrap()))
        .collect()
}

#[cfg_attr(
    pere_embed_test_corpus,
    ignore = "source scans require the build checkout"
)]
#[test]
fn every_source_file_matches_a_context_doc_route() {
    let missing = unrouted(routed_sources(), &all_routes());
    assert!(
        missing.is_empty(),
        "no docs/context/*.org `#+routes:` line covers {missing:#?}; add the path to the doc of its area (and its row to the routing tables)"
    );
}

#[cfg_attr(
    pere_embed_test_corpus,
    ignore = "source scans require the build checkout"
)]
#[test]
fn every_source_route_matches_a_source_file() {
    for route in all_routes() {
        if route.starts_with("src/") || route.starts_with("crates/") {
            assert!(
                sources().iter().any(|(path, _)| route_matches(route, path))
                    || route.strip_suffix("/*").is_some_and(|directory| {
                        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                            .join(directory)
                            .is_dir()
                    }),
                "route {route} matches no source file or directory"
            );
        }
    }
}

#[test]
fn every_context_doc_is_checked() {
    let embedded: Vec<&str> = CONTEXT_DOCS.iter().map(|(path, _)| *path).collect();
    for (path, _) in org_files() {
        if path.starts_with("docs/context/") {
            assert!(embedded.contains(&path), "add {path} to CONTEXT_DOCS");
        }
    }
    assert!(!embedded.is_empty());
}

#[test]
fn the_route_check_reports_an_unrouted_path() {
    let routes = routes_of("#+title: x\n#+routes: src/a.rs src/b/* crates/pere-render/src/*\n");
    assert_eq!(routes, ["src/a.rs", "src/b/*", "crates/pere-render/src/*"]);
    let paths = [
        "src/a.rs",
        "src/b/c.rs",
        "src/d.rs",
        "src/ab.rs",
        "crates/pere-render/src/lib.rs",
        "crates/pere-text/src/lib.rs",
    ];
    assert_eq!(
        unrouted(paths.into_iter(), &routes),
        ["src/d.rs", "src/ab.rs", "crates/pere-text/src/lib.rs"]
    );
}

#[cfg_attr(
    pere_embed_test_corpus,
    ignore = "source scans require the build checkout"
)]
#[test]
fn workspace_crate_sources_are_read_and_routed() {
    for required in [
        "crates/pere-render/src/lib.rs",
        "crates/pere-text/src/lib.rs",
    ] {
        assert!(sources().iter().any(|(path, _)| *path == required));
    }
    assert!(unrouted(routed_sources(), &all_routes()).is_empty());
}

#[test]
fn every_context_doc_has_a_row_in_the_agents_routing_table() {
    let guide = std::str::from_utf8(AGENTS_GUIDE).unwrap();
    let table = &guide[guide.find("## Context docs").expect("routing section")..];
    for (path, _) in CONTEXT_DOCS {
        assert!(table.contains(path), "AGENTS.md routing table lacks {path}");
    }
}
