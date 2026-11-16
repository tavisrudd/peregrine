//! Import-direction guard (test-only).
//!
//! Production code outside the TUI does not import from `crate::tui`: the
//! TUI is the top layer, and lower layers that name its items make it a
//! dependency hub. Today's violations are frozen in `ALLOWED`, one entry per
//! file and imported name. The list shrinks: each extraction card that moves
//! an item to a neutral module deletes its own entries, and new entries are
//! not added except by a supervisor's recorded decision that names the card
//! removing them (the C1241 face-declaration edges, removed by C1249). A new
//! edge fails the guard, and so does an entry whose edge is gone.
//!
//! Exempt by name: `src/tui.rs` and everything under `src/tui/` (the TUI
//! itself), `src/main.rs`, `src/lib.rs` and `src/cli.rs` (the application
//! layer that starts the TUI), and test-only files (`is_test_only_source`).
//!
//! The workspace's lower crates (`crates/*`, such as `pere-runtime`) sit
//! below the whole application. The first line of that check is each lower
//! crate's manifest: no dependency table (normal, development, build, or a
//! target's) names the application library package, `peregrine`, whether by
//! key, by `package =` or by a path to the
//! workspace root; `ALLOWED_APPLICATION_DEPENDENCIES` would list a reasoned
//! exception and is empty. The `pere-bin` package is the application entry
//! point, not a lower crate, and depends on the application library. The second
//! line is lower crates' production source, which
//! never names the application (`peregrine::`, `use peregrine` or
//! `extern crate peregrine`, an alias included) and never names the TUI.

use std::collections::BTreeSet;

use crate::test_fixtures::{is_test_only_source, production_part, sources};

/// Today's edges as `(file, name)`, where the name is the path after
/// `crate::tui::` (`self` for the module itself). Sorted; shrinks except as
/// the module documentation records.
const ALLOWED: &[(&str, &str)] = &[
    ("src/directory.rs", "entry_view::EntryLoad"),
    ("src/directory.rs", "entry_view::EntryPolicy"),
    ("src/directory.rs", "entry_view::EntrySnapshot"),
    ("src/directory.rs", "entry_view::EntrySource"),
    ("src/directory.rs", "root_policy::RootPolicy"),
    ("src/directory.rs", "root_policy::RootPolicy::resolve"),
    ("src/directory/scan.rs", "entry_view::EntryLoad"),
    ("src/directory/summary.rs", "faces::OUTLINE_FRONT_MATTER"),
    ("src/directory/summary.rs", "faces::OUTLINE_PATH"),
    ("src/directory/summary.rs", "faces::SEARCH_LINE"),
    ("src/directory/summary.rs", "faces::SyntaxTheme"),
    ("src/directory/summary.rs", "faces::settings"),
    ("src/directory/summary.rs", "highlight_excerpt"),
    ("src/mode.rs", "entry_view::EntrySource"),
    ("src/mode.rs", "faces"),
    ("src/mode.rs", "faces::FaceId"),
    // C1241: mode packages declare their own faces with the TUI's face
    // declaration types. C1249 removes these edges when face definitions
    // move into `pere-core`.
    ("src/mode.rs", "faces::FaceRef"),
    ("src/mode.rs", "faces::PackageFaces"),
    ("src/mode.rs", "help::HelpBuffer"),
    ("src/mode.rs", "keymap::Keymap"),
    ("src/mode.rs", "keymap::Keymap::document_defaults"),
    ("src/mode.rs", "message_log::LogBuffer"),
    ("src/mode.rs", "message_log::MessageLog"),
    // C1241 edges; C1249 removes them with the face-definition move.
    ("src/mode/package.rs", "faces::NO_FACES"),
    ("src/mode/package.rs", "faces::PackageFaces"),
    ("src/mode/packages.rs", "faces::LINK"),
    ("src/mode/packages.rs", "faces::package_faces"),
    ("src/pick.rs", "encode_base64"),
    ("src/render.rs", "faces"),
    ("src/render.rs", "faces::FaceId"),
    ("src/render/code.rs", "faces"),
    ("src/render/code.rs", "faces::SyntaxTheme"),
    ("src/render/fused.rs", "faces"),
    ("src/render/table.rs", "faces"),
];

/// Files of the application layer, which starts the TUI.
const APPLICATION_LAYER: &[&str] = &["src/main.rs", "src/lib.rs", "src/cli.rs"];

fn is_scanned(path: &str) -> bool {
    path != "src/tui.rs"
        && !path.starts_with("src/tui/")
        && !APPLICATION_LAYER.contains(&path)
        && !is_test_only_source(path)
}

fn production_code(text: &str) -> String {
    production_part(text)
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The `crate::tui` items the production part of `text` names, each as the
/// path after `crate::tui::`: `use` items (grouped and nested groups
/// expanded, globs as `x::*`, `as` renames dropped), re-exports, and fully
/// qualified uses in expressions and types. A bare `crate::tui` is `self`.
/// Limitation: after `use crate::tui;` the `tui::X` uses in that file are not
/// tracked separately. Comment lines are ignored.
fn tui_edges(text: &str) -> BTreeSet<String> {
    let code = production_code(text);
    let mut edges = BTreeSet::new();
    let marker = regex::Regex::new(r"\bcrate::tui\b").unwrap();
    for found in marker.find_iter(&code) {
        // `crate::tui_x` has no word boundary after `tui`, so it never
        // matches here.
        let rest = &code.as_bytes()[found.end()..];
        match rest.strip_prefix(b"::") {
            Some(path) => {
                parse_tree(path, "", &mut edges);
            }
            None => {
                edges.insert("self".to_owned());
            }
        }
    }
    edges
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
        } else if name == "peregrine::" {
            problems.push(format!(
                "{file} names the application from a lower workspace crate: move the item down instead"
            ));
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

/// A lower workspace crate's file, which may not name the application.
fn is_lower_crate(path: &str) -> bool {
    path.starts_with("crates/") && !is_test_only_source(path)
}

/// Whether the production part of `text` names the application crate: a
/// qualified path, a `use` of the crate (an alias included) or an
/// `extern crate`.
fn names_application(text: &str) -> bool {
    let application = regex::Regex::new(
        r"\bperegrine\s*::|\buse\s+(?:::\s*)?peregrine\b|\bextern\s+crate\s+peregrine\b",
    )
    .unwrap();
    application.is_match(&production_code(text))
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
fn application_dependencies(manifest: &str, text: &str) -> Vec<String> {
    const TABLES: [&str; 3] = ["dependencies", "dev-dependencies", "build-dependencies"];
    let parsed: toml::Table = text
        .parse()
        .unwrap_or_else(|error| panic!("{manifest}: {error}"));
    let crate_dir = std::path::Path::new(manifest)
        .parent()
        .expect("manifest in a crate directory");
    let names_application = |name: &str, spec: &toml::Value| {
        let package = spec
            .get("package")
            .and_then(toml::Value::as_str)
            .unwrap_or(name);
        let root = spec
            .get("path")
            .and_then(toml::Value::as_str)
            .is_some_and(|path| resolves_to_root(crate_dir, path));
        package == APPLICATION_PACKAGE || root
    };
    let mut found = Vec::new();
    let mut check = |label: String, table: Option<&toml::Value>| {
        if let Some(table) = table.and_then(toml::Value::as_table)
            && table
                .iter()
                .any(|(name, spec)| names_application(name, spec))
        {
            found.push(label);
        }
    };
    for kind in TABLES {
        check(kind.to_owned(), parsed.get(kind));
    }
    if let Some(targets) = parsed.get("target").and_then(toml::Value::as_table) {
        for (target, tables) in targets {
            for kind in TABLES {
                check(format!("target.'{target}'.{kind}"), tables.get(kind));
            }
        }
    }
    found
}

/// Whether `path`, relative to `crate_dir` (itself relative to the workspace
/// root), names the workspace root.
fn resolves_to_root(crate_dir: &std::path::Path, path: &str) -> bool {
    let mut parts: Vec<std::ffi::OsString> = Vec::new();
    for component in crate_dir.join(path).components() {
        match component {
            std::path::Component::ParentDir => {
                if parts.pop().is_none() {
                    return false;
                }
            }
            std::path::Component::Normal(part) => parts.push(part.to_owned()),
            _ => {}
        }
    }
    parts.is_empty()
}

/// One message per lower crate manifest table that depends on the
/// application without an allowed reason.
fn manifest_problems(manifests: &[(&str, &str)]) -> Vec<String> {
    let mut problems = Vec::new();
    for (manifest, text) in manifests {
        let parsed: toml::Table = text
            .parse()
            .unwrap_or_else(|error| panic!("{manifest}: {error}"));
        // The executable starts the application; its dependency points down
        // to the library, unlike an edge from a lower workspace crate.
        if parsed
            .get("package")
            .and_then(|p| p.get("name"))
            .and_then(toml::Value::as_str)
            == Some("pere-bin")
        {
            continue;
        }
        for table in application_dependencies(manifest, text) {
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
    let constructor = regex::Regex::new(r"\bTerminalRelease\s*::\s*new\b").unwrap();
    for (path, text) in sources {
        if *path != "src/tui/external.rs"
            && !is_test_only_source(path)
            && constructor.is_match(&production_code(text))
        {
            actual.insert(((*path).to_owned(), "TerminalRelease::new".to_owned()));
        }
        if is_scanned(path) {
            for name in tui_edges(text) {
                actual.insert(((*path).to_owned(), name));
            }
        }
        if is_lower_crate(path) && names_application(text) {
            actual.insert(((*path).to_owned(), "peregrine::".to_owned()));
        }
    }
    actual
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edges(text: &str) -> Vec<String> {
        tui_edges(text).into_iter().collect()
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
        assert_eq!(edges("use crate::tui::faces::Face;"), ["faces::Face"]);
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
            edges("fn f(x: crate::tui::faces::Face) -> Vec<crate::tui::Id<u8>> {}"),
            ["Id", "faces::Face"]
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
            ("src/main.rs", text),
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
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut manifests = Vec::new();
        for entry in std::fs::read_dir(root.join("crates")).unwrap() {
            let path = entry.unwrap().path().join("Cargo.toml");
            if path.is_file() {
                let relative = path.strip_prefix(root).unwrap().to_str().unwrap();
                manifests.push((relative.to_owned(), std::fs::read_to_string(&path).unwrap()));
            }
        }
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
        let problems = manifest_problems(&manifests);
        assert!(problems.is_empty(), "\n{}", problems.join("\n"));
    }

    #[test]
    fn a_manifest_dependency_on_the_application_fails() {
        let manifest = "crates/pere-runtime/Cargo.toml";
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
            let problems = manifest_problems(&[(manifest, planted)]);
            assert_eq!(problems.len(), 1, "{planted}: {problems:?}");
            assert!(
                problems[0].contains(manifest) && problems[0].contains(&format!("[{table}]")),
                "{problems:?}"
            );
        }
        let dependency = "[dependencies]\nperegrine = { path = \"../..\" }\n";
        let entry = format!("[package]\nname = \"pere-bin\"\n{dependency}");
        let lower = format!("[package]\nname = \"pere-runtime\"\n{dependency}");
        assert!(manifest_problems(&[("crates/entry/Cargo.toml", &entry)]).is_empty());
        assert_eq!(
            manifest_problems(&[("crates/pere-runtime/Cargo.toml", &lower)]).len(),
            1
        );
        let clean = "[dependencies]\npere-text = { path = \"../pere-text\" }\nlibc = \"0.2\"\n\
                     [dev-dependencies]\npere-test-support = { path = \"../pere-test-support\" }\n";
        assert!(manifest_problems(&[(manifest, clean)]).is_empty());
    }

    #[cfg_attr(
        pere_embed_test_corpus,
        ignore = "source scans require the build checkout"
    )]
    #[test]
    fn a_lower_crate_naming_the_application_or_the_tui_fails() {
        assert!(
            sources()
                .iter()
                .any(|(path, _)| *path == "crates/pere-runtime/src/worker.rs")
        );
        let worker = "crates/pere-runtime/src/worker.rs";
        for planted in [
            "use peregrine::tui::faces::FaceId;",
            "fn f() { peregrine::mode::mode_for(x) }",
            "use peregrine as app;\nfn f() { app::run(x) }",
            "use ::peregrine as app;",
            "extern crate peregrine as app;",
            "use crate::tui::keymap::Command;",
        ] {
            let problems = compare(&actual_edges(&[(worker, planted)]), &[]);
            assert_eq!(problems.len(), 1, "{planted}: {problems:?}");
            assert!(problems[0].contains(worker), "{problems:?}");
        }
        // Comments, test modules and the runtime's own tests are not edges.
        for clean in [
            "// see peregrine::tui",
            "fn f() {}\n#[cfg(test)]\nmod tests {\n    use peregrine::x;\n}\n",
            "let name = \"peregrine\";",
            "use peregrine_like::x;",
        ] {
            assert!(actual_edges(&[(worker, clean)]).is_empty(), "{clean}");
        }
        assert!(actual_edges(&[("src/cli.rs", "use peregrine::x;")]).is_empty());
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
            "use crate::tui::faces::FaceId;",
        )]);
        assert!(found.contains(&(
            "crates/pere-render/src/lib.rs".to_owned(),
            "faces::FaceId".to_owned()
        )));
    }
}

#[cfg(test)]
#[path = "import_guard/regression_tests.rs"]
mod regression_tests;
