//! Test-only guard for the routing of the context docs.
//!
//! Each `docs/context/*.org` file names the paths it covers on one
//! `#+routes:` line: space-separated repository-relative paths, where a
//! trailing `*` matches every path with that prefix. `AGENTS.md` and
//! `performance.org` route an agent to the doc of the area it changes, so a
//! source file that no doc claims is a file whose area has no doc to read.

use crate::test_fixtures::{fixture, ORG_FILES, SOURCES};

/// Every context doc, embedded so the test runs away from its checkout.
const CONTEXT_DOCS: &[(&str, &[u8])] = &[
    fixture!("docs/context/background-work.org"),
    fixture!("docs/context/cards.org"),
    fixture!("docs/context/drawing-and-input.org"),
    fixture!("docs/context/file-info-and-external.org"),
    fixture!("docs/context/measurement.org"),
    fixture!("docs/context/navigation-and-pickers.org"),
    fixture!("docs/context/org-links.org"),
    fixture!("docs/context/render.org"),
    fixture!("docs/context/source-view.org"),
    fixture!("docs/context/ui-testing.org"),
];

/// The `CLAUDE.md` of each directory that holds one area's code, each the
/// single line `@<relative path of the context doc>`.
const DIRECTORY_POINTERS: &[(&str, &[u8])] = &[
    fixture!("src/render/CLAUDE.md"),
    fixture!("src/source_outline/CLAUDE.md"),
    fixture!("src/tui/source_view/CLAUDE.md"),
    fixture!("src/tui/file_info/CLAUDE.md"),
    fixture!("crates/ov-render/CLAUDE.md"),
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

fn all_routes() -> Vec<&'static str> {
    CONTEXT_DOCS
        .iter()
        .flat_map(|(_, bytes)| routes_of(std::str::from_utf8(bytes).unwrap()))
        .collect()
}

#[test]
fn every_source_file_matches_a_context_doc_route() {
    let missing = unrouted(SOURCES.iter().map(|(path, _)| *path), &all_routes());
    assert!(
        missing.is_empty(),
        "no docs/context/*.org `#+routes:` line covers {missing:#?}; add the path to the doc of its area (and its row to the routing tables)"
    );
}

#[test]
fn every_src_route_matches_a_source_file() {
    for route in all_routes() {
        if route.starts_with("src/") {
            assert!(
                SOURCES.iter().any(|(path, _)| route_matches(route, path)),
                "route {route} matches no source file"
            );
        }
    }
}

#[test]
fn every_context_doc_is_checked() {
    let embedded: Vec<&str> = CONTEXT_DOCS.iter().map(|(path, _)| *path).collect();
    for (path, _) in ORG_FILES {
        if path.starts_with("docs/context/") {
            assert!(embedded.contains(path), "add {path} to CONTEXT_DOCS");
        }
    }
    assert!(!embedded.is_empty());
}

#[test]
fn the_route_check_reports_an_unrouted_path() {
    let routes = routes_of("#+title: x\n#+routes: src/a.rs src/b/*\n");
    assert_eq!(routes, ["src/a.rs", "src/b/*"]);
    let paths = ["src/a.rs", "src/b/c.rs", "src/d.rs", "src/ab.rs"];
    assert_eq!(
        unrouted(paths.into_iter(), &routes),
        ["src/d.rs", "src/ab.rs"]
    );
}

#[test]
fn every_directory_pointer_names_a_context_doc() {
    for (path, bytes) in DIRECTORY_POINTERS {
        let directory = path.strip_suffix("CLAUDE.md").unwrap();
        let text = std::str::from_utf8(bytes).unwrap();
        let target = text
            .trim()
            .strip_prefix('@')
            .unwrap_or_else(|| panic!("{path}: {text:?}"));
        let mut parts: Vec<&str> = directory
            .split('/')
            .filter(|part| !part.is_empty())
            .collect();
        for step in target.split('/') {
            if step == ".." {
                parts.pop();
            } else {
                parts.push(step);
            }
        }
        let resolved = parts.join("/");
        assert!(
            CONTEXT_DOCS.iter().any(|(doc, _)| *doc == resolved),
            "{path} points at {resolved}, which is no context doc"
        );
    }
}
