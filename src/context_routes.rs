//! Test-only guard for the routing of the context docs.
//!
//! Each `docs/context/*.org` file names the paths it covers on one
//! `#+routes:` line: space-separated repository-relative paths, where a
//! trailing `*` matches every path with that prefix. `AGENTS.md` and
//! `performance.org` route an agent to the doc of the area it changes, so a
//! source file that no doc claims is a file whose area has no doc to read.

use crate::test_fixtures::{checkout_fixture, org_files, sources, test_module_owner};

/// Context documents from the existing Org corpus reader.
fn context_docs() -> impl Iterator<Item = (&'static str, &'static [u8])> {
    org_files().filter(|(path, _)| path.starts_with("docs/context/"))
}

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
    context_docs()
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
    let docs: Vec<_> = context_docs().collect();
    assert!(!docs.is_empty());
    for (path, bytes) in docs {
        assert!(
            std::str::from_utf8(bytes)
                .unwrap()
                .lines()
                .any(|line| line.starts_with("#+routes:")),
            "{path} has no routes line"
        );
    }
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

#[cfg_attr(
    pere_embed_test_corpus,
    ignore = "source scans require the build checkout"
)]
#[test]
fn every_context_doc_has_a_row_in_the_agents_routing_table() {
    let (_, bytes) = checkout_fixture("AGENTS.md");
    let guide = std::str::from_utf8(&bytes).unwrap();
    let table = &guide[guide.find("## Context docs").expect("routing section")..];
    for (path, _) in context_docs() {
        assert!(table.contains(path), "AGENTS.md routing table lacks {path}");
    }
}
