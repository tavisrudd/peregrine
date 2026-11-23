//! Import-direction guard (test-only).
//!
//! Production code outside the TUI does not import from `crate::tui`: the
//! TUI is the top layer, and lower layers that name its items make it a
//! dependency hub. Today's violations are frozen in `ALLOWED`, one entry per
//! file and imported name. The list shrinks: each extraction card that moves
//! an item to a neutral module deletes its own entries, and new entries are
//! not added except by a supervisor's recorded decision that names the card
//! removing them. A new
//! edge fails the guard, and so does an entry whose edge is gone.
//!
//! Exempt by name: `src/tui.rs` and everything under `src/tui/` (the TUI
//! itself), `crates/pere-bin/src/main.rs`, `src/lib.rs` and `src/cli.rs` (the application
//! layer that starts the TUI), and test-only files (`is_test_only_source`).
//!
//! The workspace's lower crates (`crates/*`, such as `pere-runtime`) sit
//! below the whole application. The first line of that check is each lower
//! crate's manifest: no dependency table (normal, development, build, or a
//! target's) names the application library package, `peregrine`, whether by
//! key, by `package =` or by a path to the
//! workspace root; `ALLOWED_APPLICATION_DEPENDENCIES` would list a reasoned
//! exception and is empty. The `pere-bin` package is the application entry
//! point, not a lower crate, and depends on the application library. The
//! production source scan also checks lower crates for TUI imports.
//!
//! This lexical guard does not resolve adversarial duplicate `#[cfg(test)]`
//! `#[path]` mounts of production files, macro splicing such as `crate::$m`,
//! `extern crate self as` aliases, or `#[path]` mounts that change `super::`
//! resolution. C1358 will enforce the boundary in the compiler's crate graph.

use regex::Regex;
use std::collections::BTreeSet;
use tree_sitter::{Node, Parser};
use tree_sitter_rust::LANGUAGE;

use crate::test_fixtures::{
    is_test_only_source, manifest_dependencies, manifest_package, production_code, sources,
};

/// Today's edges as `(file, name)`, where the name is the path after
/// `crate::tui::` (`self` for the module itself). Sorted; shrinks except as
/// the module documentation records.
const ALLOWED: &[(&str, &str)] = &[
    ("src/mode.rs", "help::HelpBuffer"),
    // Temporary until C1389 (excerpt highlighter moves below the viewer).
    ("src/mode.rs", "highlight_excerpt"),
    ("src/mode.rs", "keymap::Keymap"),
    ("src/mode.rs", "message_log::LogBuffer"),
    ("src/mode.rs", "message_log::MessageLog"),
    ("src/mode.rs", "selection::SelectionSnapshot"),
    ("src/mode.rs", "selection::review::SelectionsBuffer"),
    ("src/pick.rs", "encode_base64"),
];

/// Files of the application layer, which starts the TUI.
const APPLICATION_LAYER: &[&str] = &["crates/pere-bin/src/main.rs", "src/lib.rs", "src/cli.rs"];

fn is_scanned(path: &str) -> bool {
    path != "src/tui.rs"
        && !path.starts_with("src/tui/")
        && !APPLICATION_LAYER.contains(&path)
        && !is_test_only_source(path)
}

/// The `crate::tui` items the production part of `text` names, each as the
/// path after `crate::tui::`: `use` items (grouped and nested groups
/// expanded, globs as `x::*`, `as` renames dropped), re-exports, and fully
/// qualified uses in expressions and types. A bare `crate::tui` is `self`.
/// Limitation: after `use crate::tui;` the `tui::X` uses in that file are not
/// tracked separately. Comment lines are ignored.
fn crate_edges(path: &str, text: &str) -> BTreeSet<String> {
    let code = production_code(text);
    let mut edges = BTreeSet::new();
    let root = Regex::new(r"\bcrate\s*::").unwrap();
    for found in root.find_iter(&code) {
        parse_tree(&code.as_bytes()[found.end()..], "", &mut edges);
    }
    // A crate alias can name any module: disallow it in guarded layers.
    if Regex::new(r"\buse\s+crate\s+as\s+\w+")
        .unwrap()
        .is_match(&code)
    {
        edges.insert("tui".to_owned());
    }
    // Resolve each relative path from the Rust module containing the source.
    let module_path = path
        .strip_prefix("src/")
        .or_else(|| path.split_once("/src/").map(|(_, tail)| tail))
        .unwrap_or(path);
    let module_path = module_path.strip_suffix(".rs").unwrap_or(module_path);
    let mut module: Vec<_> = module_path.split('/').collect();
    if module.last() == Some(&"mod")
        || module.last() == Some(&"lib")
        || module.last() == Some(&"main")
    {
        module.pop();
    }
    let relative = Regex::new(r"(?:\bsuper\s*::\s*)+").unwrap();
    let parent = Regex::new(r"\bsuper\s*::").unwrap();
    for found in relative.find_iter(&code) {
        let mut prefix = module.clone();
        for _ in parent.find_iter(found.as_str()) {
            prefix.pop();
        }
        let mut relative_edges = BTreeSet::new();
        parse_tree(
            &code.as_bytes()[found.end()..],
            &prefix.join("::"),
            &mut relative_edges,
        );
        edges.extend(relative_edges);
    }
    edges
}

/// Guarded modules use explicit imports so aliases and globs cannot hide edges.
fn import_form_problems(path: &str, text: &str) -> Vec<String> {
    import_form_problems_with(path, text, |_, _, _| false)
}

fn import_form_problems_with(
    path: &str,
    text: &str,
    mut inspect: impl FnMut(Node<'_>, &str, &mut Vec<String>) -> bool,
) -> Vec<String> {
    let code = production_code(text);
    let mut parser = Parser::new();
    parser
        .set_language(&LANGUAGE.into())
        .expect("Rust grammar loads");
    let tree = parser.parse(&code, None).expect("Rust source parses");
    let mut pending = vec![tree.root_node()];
    let mut problems = Vec::new();
    while let Some(node) = pending.pop() {
        if inspect(node, &code, &mut problems) {
            continue;
        }
        match node.kind() {
            "use_wildcard" => problems.push(format!("{path} uses a glob import")),
            "use_as_clause" => {
                let alias = node
                    .child_by_field_name("alias")
                    .and_then(|alias| alias.utf8_text(code.as_bytes()).ok())
                    .unwrap_or("_");
                // These two named imports are known types, not modules.
                let mut parent = node.parent();
                while parent.is_some_and(|item| item.kind() != "use_declaration") {
                    parent = parent.and_then(|item| item.parent());
                }
                let declaration = parent
                    .and_then(|item| item.utf8_text(code.as_bytes()).ok())
                    .unwrap_or("");
                let known_type_alias = matches!(
                    (path, declaration.trim()),
                    (
                        "src/latex.rs",
                        "use pulldown_latex::{Parser as MathParser, RenderConfig, Storage, push_mathml};"
                    ) | (
                        "src/directory/content.rs",
                        "pub(crate) use crate::search_pattern::syntax::MatchScope as ContentScope;"
                    )
                ) || (path == "src/tui/source_view.rs"
                    && matches!(
                        (alias, declaration.trim()),
                        ("ViewCommand", "use super::keymap::Command as ViewCommand;")
                            | ("C", "use super::keymap::Command as C;")
                            | ("A", "use super::search_ui::SearchKeyAction as A;")
                            | (
                                "A",
                                "use super::search_ui::{SearchFinish, SearchKeyAction as A};"
                            )
                    ))
                    || (path == "src/tui/source_view.rs"
                        && alias == "SourceTreeSearch"
                        && node.utf8_text(code.as_bytes()).ok()
                            == Some("TreeSearch as SourceTreeSearch")
                        && declaration.trim().starts_with("use super::outline_tree::{"));
                if alias != "_" && !known_type_alias {
                    problems.push(format!("{path} uses a named import alias: {alias}"));
                }
            }
            _ => {}
        }
        let mut cursor = node.walk();
        pending.extend(node.named_children(&mut cursor));
    }
    problems
}

/// Re-exporting the viewer hides an upward edge from other modules.
fn public_tui_reexports(path: &str, text: &str) -> Vec<String> {
    if path == "src/tui.rs" || path.starts_with("src/tui/") || is_test_only_source(path) {
        return Vec::new();
    }
    let code = production_code(text);
    let mut parser = Parser::new();
    parser
        .set_language(&LANGUAGE.into())
        .expect("Rust grammar loads");
    let tree = parser.parse(&code, None).expect("Rust source parses");
    let viewer = Regex::new(r"\btui\b").unwrap();
    let mut pending = vec![tree.root_node()];
    let mut problems = Vec::new();
    while let Some(node) = pending.pop() {
        let mut cursor = node.walk();
        if matches!(node.kind(), "use_declaration" | "type_item")
            && node
                .named_children(&mut cursor)
                .any(|child| child.kind() == "visibility_modifier")
            && let Ok(declaration) = node.utf8_text(code.as_bytes())
            && viewer.is_match(declaration)
        {
            problems.push(format!("{path} re-exports viewer item: {declaration}"));
        }
        let mut cursor = node.walk();
        pending.extend(node.named_children(&mut cursor));
    }
    problems
}

fn tui_edges(path: &str, text: &str) -> BTreeSet<String> {
    crate_edges(path, text)
        .into_iter()
        .filter_map(|edge| {
            if edge == "tui" || edge == "self" {
                Some("self".to_owned())
            } else {
                edge.strip_prefix("tui::").map(str::to_owned)
            }
        })
        .collect()
}

fn skip_space(mut text: &[u8]) -> &[u8] {
    while let [first, tail @ ..] = text {
        if !first.is_ascii_whitespace() {
            break;
        }
        text = tail;
    }
    text
}

fn identifier(text: &[u8]) -> usize {
    text.iter()
        .take_while(|byte| byte.is_ascii_alphanumeric() || **byte == b'_')
        .count()
}

/// Parses one use tree (a path, optionally ending in a glob or a group) or an
/// expression path from `text` below `prefix`; returns the unparsed rest.
fn parse_tree<'a>(text: &'a [u8], prefix: &str, edges: &mut BTreeSet<String>) -> &'a [u8] {
    let mut text = skip_space(text);
    if let Some(mut inner) = text.strip_prefix(b"{") {
        loop {
            inner = skip_space(inner);
            if let Some(rest) = inner.strip_prefix(b"}") {
                return rest;
            }
            if let Some(rest) = inner.strip_prefix(b",") {
                inner = rest;
                continue;
            }
            if inner.is_empty() {
                return inner;
            }
            let rest = parse_tree(inner, prefix, edges);
            if rest.len() == inner.len() {
                // Not a use tree item; stop rather than loop.
                return rest;
            }
            inner = rest;
        }
    }
    let mut path = prefix.to_owned();
    let mut ended_on_item = false;
    loop {
        let length = identifier(text);
        if length == 0 {
            break;
        }
        let name = std::str::from_utf8(&text[..length]).unwrap();
        text = &text[length..];
        // `self` inside a group names the prefix itself.
        if !(name == "self" && !path.is_empty() && !prefix.is_empty() && path == prefix) {
            if !path.is_empty() {
                path.push_str("::");
            }
            path.push_str(name);
        }
        ended_on_item = true;
        let Some(after) = text.strip_prefix(b"::") else {
            break;
        };
        if let Some(rest) = after.strip_prefix(b"*") {
            edges.insert(format!("{path}::*"));
            return rest;
        }
        if after.starts_with(b"{") {
            return parse_tree(after, &path, edges);
        }
        if identifier(after) == 0 {
            // `Type::<T>::new`: the path ends before the turbofish.
            break;
        }
        text = after;
    }
    if ended_on_item {
        edges.insert(path);
    }
    // An `as` rename names no further edge.
    let after = skip_space(text);
    if let Some(rest) = after.strip_prefix(b"as ").filter(|_| ended_on_item) {
        let renamed = skip_space(rest);
        return &renamed[identifier(renamed)..];
    }
    text
}

/// What differs between the edges found in the sources and `allowed`: one
/// message per new edge and per stale entry.
fn compare(actual: &BTreeSet<(String, String)>, allowed: &[(&str, &str)]) -> Vec<String> {
    let mut problems = Vec::new();
    for (file, name) in actual {
        if name == "TerminalRelease::new" {
            problems.push(format!("{file} mints a terminal release outside its owner"));
        } else if !allowed.contains(&(file.as_str(), name.as_str())) {
            problems.push(format!(
                "{file} imports crate::tui::{name}: move the item to a neutral module instead of importing it from the TUI"
            ));
        }
    }
    for (file, name) in allowed {
        if !actual.contains(&(file.to_string(), name.to_string())) {
            problems.push(format!(
                "stale ALLOWED entry ({file}, {name}): the edge is gone, remove it from ALLOWED"
            ));
        }
    }
    problems
}

/// The application package, which lower crates never depend on.
const APPLICATION_PACKAGE: &str = "peregrine";

/// Reasoned exceptions as `(manifest, table, reason)`; empty, and a new entry
/// needs the reason a lower crate must build the application.
const ALLOWED_APPLICATION_DEPENDENCIES: &[(&str, &str, &str)] = &[];

/// The dependency tables of the lower crate manifest at `manifest` (a path
/// such as `crates/pere-runtime/Cargo.toml`) that name the application, by
/// key, by `package =` or by a `path =` that resolves to the workspace root.
/// Each table is named as Cargo spells it (`dev-dependencies`, or
/// `target.'cfg(unix)'.dependencies`).
fn application_dependencies(manifest: &str, text: &str, workspace: &toml::Table) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for dependency in manifest_dependencies(manifest, text, workspace) {
        let root = dependency
            .path
            .as_ref()
            .is_some_and(|path| path.as_os_str().is_empty());
        if (dependency.package == APPLICATION_PACKAGE || root) && !found.contains(&dependency.table)
        {
            found.push(dependency.table);
        }
    }
    found
}

/// One message per lower crate manifest table that depends on the
/// application without an allowed reason.
fn manifest_problems(manifests: &[(&str, &str)], workspace: &toml::Table) -> Vec<String> {
    let mut problems = Vec::new();
    for (manifest, text) in manifests {
        // The executable starts the application; its dependency points down
        // to the library, unlike an edge from a lower workspace crate.
        if manifest_package(manifest, text).as_deref() == Some("pere-bin") {
            continue;
        }
        for table in application_dependencies(manifest, text, workspace) {
            if !ALLOWED_APPLICATION_DEPENDENCIES
                .iter()
                .any(|(file, allowed, _)| file == manifest && *allowed == table)
            {
                problems.push(format!(
                    "{manifest} [{table}] depends on the application package: a lower crate never builds it"
                ));
            }
        }
    }
    problems
}

fn actual_edges(sources: &[(&str, &str)]) -> BTreeSet<(String, String)> {
    let mut actual = BTreeSet::new();
    let constructor = Regex::new(r"\bTerminalRelease\s*::\s*new\b").unwrap();
    for (path, text) in sources {
        if *path != "src/tui/external.rs"
            && !is_test_only_source(path)
            && constructor.is_match(&production_code(text))
        {
            actual.insert(((*path).to_owned(), "TerminalRelease::new".to_owned()));
        }
        if is_scanned(path) {
            for name in tui_edges(path, text) {
                actual.insert(((*path).to_owned(), name));
            }
        }
    }
    actual
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edges(text: &str) -> Vec<String> {
        tui_edges("src/directory/scan.rs", text)
            .into_iter()
            .collect()
    }

    #[cfg_attr(
        pere_embed_test_corpus,
        ignore = "source scans require the build checkout"
    )]
    #[test]
    fn production_code_outside_the_tui_imports_only_allowed_tui_edges() {
        assert!(sources().len() > 10, "found {}", sources().len());
        let mut sorted = ALLOWED.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted, ALLOWED, "ALLOWED must be sorted without duplicates");
        let actual = actual_edges(sources());
        let problems = compare(&actual, ALLOWED);
        assert!(problems.is_empty(), "\n{}", problems.join("\n"));
    }

    #[cfg_attr(
        pere_embed_test_corpus,
        ignore = "source scans require the build checkout"
    )]
    #[test]
    fn terminal_release_mint_is_reserved_for_the_release_owner() {
        let sources = [
            ("src/tui/external.rs", "TerminalRelease::new()"),
            ("src/tui/external/tests.rs", "TerminalRelease::new()"),
            (
                "crates/pere-runtime/src/worker.rs",
                "crate::worker::TerminalRelease\n :: new()",
            ),
        ];
        let problems = compare(&actual_edges(&sources), &[]);
        assert_eq!(problems.len(), 1);
        assert!(problems[0].contains("crates/pere-runtime/src/worker.rs"));
    }

    #[test]
    fn simple_and_reexported_uses_are_edges() {
        assert_eq!(edges("use crate::tui::theme::Theme;"), ["theme::Theme"]);
        assert_eq!(edges("pub use crate::tui::x::Y;"), ["x::Y"]);
        assert_eq!(edges("pub(crate) use crate::tui::x::Y;"), ["x::Y"]);
        assert_eq!(edges("use crate::tui::x::Y as Z;"), ["x::Y"]);
    }

    #[test]
    fn grouped_uses_expand_nested_and_multi_line_groups() {
        assert_eq!(
            edges("use crate::tui::{a, b::{C, D}, e as f};"),
            ["a", "b::C", "b::D", "e"]
        );
        assert_eq!(
            edges("use crate::tui::{\n    a,\n    b::{\n        C,\n        D,\n    },\n};"),
            ["a", "b::C", "b::D"]
        );
        assert_eq!(edges("use crate::tui::x::{self, Y};"), ["x", "x::Y"]);
    }

    #[test]
    fn globs_and_bare_module_imports_are_edges() {
        assert_eq!(edges("use crate::tui::x::*;"), ["x::*"]);
        assert_eq!(edges("use crate::tui::{x::*, y};"), ["x::*", "y"]);
        assert_eq!(edges("use crate::tui;"), ["self"]);
        assert_eq!(edges("use crate::tui as t;"), ["self"]);
    }

    #[test]
    fn fully_qualified_uses_in_code_are_edges() {
        assert_eq!(edges("let s = crate::tui::strip_ansi(s);"), ["strip_ansi"]);
        assert_eq!(
            edges("fn f(x: crate::tui::theme::Theme) -> Vec<crate::tui::Id<u8>> {}"),
            ["Id", "theme::Theme"]
        );
        assert_eq!(edges("crate::tui::Foo::new()"), ["Foo::new"]);
        assert_eq!(edges("crate::tui::Foo::<u8>::new()"), ["Foo"]);
        assert_eq!(edges("(a, crate::tui::b)"), ["b"]);
        assert_eq!(edges("{ crate::tui::b }"), ["b"]);
    }

    #[test]
    fn comments_lookalikes_and_test_blocks_are_not_edges() {
        assert!(edges("// use crate::tui::x::Y;\n/// see crate::tui::z\n").is_empty());
        assert!(edges("use crate::tuiextra::Y;\nuse crate::tui_x::Z;").is_empty());
        assert_eq!(
            edges("use crate::tui::a;\n#[cfg(test)]\nmod tests {\n    use crate::tui::b;\n}\n"),
            ["a"]
        );
    }

    #[test]
    fn the_comparison_reports_new_edges_and_stale_entries() {
        let actual = BTreeSet::from([
            ("src/a.rs".to_owned(), "x::Y".to_owned()),
            ("src/b.rs".to_owned(), "z".to_owned()),
        ]);
        let allowed = [("src/a.rs", "x::Y"), ("src/c.rs", "gone")];
        let problems = compare(&actual, &allowed);
        assert_eq!(problems.len(), 2, "{problems:?}");
        assert!(problems[0].contains("src/b.rs") && problems[0].contains("neutral module"));
        assert!(problems[1].contains("src/c.rs") && problems[1].contains("remove it from ALLOWED"));
        assert!(compare(&actual, &[("src/a.rs", "x::Y"), ("src/b.rs", "z")]).is_empty());
    }

    #[cfg_attr(
        pere_embed_test_corpus,
        ignore = "source scans require the build checkout"
    )]
    #[test]
    fn only_the_application_layer_tests_and_the_tui_are_exempt() {
        let text = "use crate::tui::x::Y;";
        let found = actual_edges(&[
            ("src/tui.rs", text),
            ("src/tui/x.rs", text),
            ("crates/pere-bin/src/main.rs", text),
            ("src/lib.rs", text),
            ("src/cli.rs", text),
            ("src/alloc_count.rs", text),
            ("src/mode.rs", text),
            ("src/tuiish.rs", text),
            ("crates/pere-render/src/lib.rs", text),
        ]);
        let files: Vec<_> = found.iter().map(|(file, _)| file.as_str()).collect();
        assert_eq!(
            files,
            [
                "crates/pere-render/src/lib.rs",
                "src/mode.rs",
                "src/tuiish.rs"
            ]
        );
    }

    #[cfg_attr(
        pere_embed_test_corpus,
        ignore = "manifest scans require the build checkout"
    )]
    #[test]
    fn lower_crate_manifests_never_depend_on_the_application() {
        let manifests = crate::test_fixtures::workspace_manifests();
        let workspace = crate::test_fixtures::workspace_dependencies(&manifests[0].1);
        let manifests: Vec<_> = manifests
            .into_iter()
            .filter(|(path, _)| path.starts_with("crates/"))
            .collect();
        assert!(
            manifests
                .iter()
                .any(|(path, _)| path == "crates/pere-runtime/Cargo.toml"),
            "{manifests:?}"
        );
        let manifests: Vec<_> = manifests
            .iter()
            .map(|(path, text)| (path.as_str(), text.as_str()))
            .collect();
        let problems = manifest_problems(&manifests, &workspace);
        assert!(problems.is_empty(), "\n{}", problems.join("\n"));
    }

    #[test]
    fn a_manifest_dependency_on_the_application_fails() {
        let manifest = "crates/pere-runtime/Cargo.toml";
        let none = toml::Table::new();
        for (planted, table) in [
            (
                "[dependencies]\nperegrine = { path = \"../..\" }\n",
                "dependencies",
            ),
            (
                "[dev-dependencies]\napp = { package = \"peregrine\", path = \"../..\" }\n",
                "dev-dependencies",
            ),
            (
                "[build-dependencies]\nviewer = { path = \"../../\" }\n",
                "build-dependencies",
            ),
            (
                "[target.'cfg(unix)'.dev-dependencies]\nperegrine = \"0.1\"\n",
                "target.'cfg(unix)'.dev-dependencies",
            ),
        ] {
            let problems = manifest_problems(&[(manifest, planted)], &none);
            assert_eq!(problems.len(), 1, "{planted}: {problems:?}");
            assert!(
                problems[0].contains(manifest) && problems[0].contains(&format!("[{table}]")),
                "{problems:?}"
            );
        }
        let dependency = "[dependencies]\nperegrine = { path = \"../..\" }\n";
        let entry = format!("[package]\nname = \"pere-bin\"\n{dependency}");
        let lower = format!("[package]\nname = \"pere-runtime\"\n{dependency}");
        assert!(manifest_problems(&[("crates/entry/Cargo.toml", &entry)], &none).is_empty());
        assert_eq!(
            manifest_problems(&[("crates/pere-runtime/Cargo.toml", &lower)], &none).len(),
            1
        );
        // An inherited alias whose root-relative path is the workspace root.
        let workspace = crate::test_fixtures::workspace_dependencies(
            "[workspace.dependencies]\napp = { path = \".\" }\n",
        );
        let inherited = "[dependencies]\napp.workspace = true\n";
        assert_eq!(
            manifest_problems(&[(manifest, inherited)], &workspace).len(),
            1
        );
        let clean = "[dependencies]\npere-text = { path = \"../pere-text\" }\nlibc = \"0.2\"\n\
                     [dev-dependencies]\npere-test-support = { path = \"../pere-test-support\" }\n";
        assert!(manifest_problems(&[(manifest, clean)], &none).is_empty());
    }

    #[cfg_attr(
        pere_embed_test_corpus,
        ignore = "source scans require the build checkout"
    )]
    #[test]
    fn a_lower_crate_naming_the_tui_fails() {
        assert!(
            sources()
                .iter()
                .any(|(path, _)| *path == "crates/pere-runtime/src/worker.rs")
        );
        let worker = "crates/pere-runtime/src/worker.rs";
        let problems = compare(
            &actual_edges(&[(worker, "use crate::tui::keymap::Command;")]),
            &[],
        );
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains(worker), "{problems:?}");
    }

    #[cfg_attr(
        pere_embed_test_corpus,
        ignore = "source scans require the build checkout"
    )]
    #[test]
    fn workspace_crate_sources_are_read_and_checked() {
        assert!(
            sources()
                .iter()
                .any(|(path, _)| *path == "crates/pere-render/src/lib.rs")
        );
        let found = actual_edges(&[(
            "crates/pere-render/src/lib.rs",
            "use crate::tui::theme::FacesFile;",
        )]);
        assert!(found.contains(&(
            "crates/pere-render/src/lib.rs".to_owned(),
            "theme::FacesFile".to_owned()
        )));
    }
}

#[cfg(test)]
#[path = "import_guard/layers.rs"]
mod layers;

#[cfg(test)]
#[path = "import_guard/generic_edges.rs"]
mod generic_edges;

#[cfg(test)]
#[path = "import_guard/regression_tests.rs"]
mod regression_tests;

#[cfg(test)]
#[path = "import_guard/view_branches.rs"]
mod view_branches;
