//! `pere-core` names no mode, grammar or package: it holds the interfaces
//! that mode packages fill, so a new mode or package never edits it (window
//! plan, `decision-modes-outside-core`). `pere-syntax`, the engines language
//! modes fill, names no language.

/// The core crate's sources and manifest, by their checkout paths.
const CORE_SOURCES: &str = "crates/pere-core/src/";
const CORE_MANIFEST: &str = "crates/pere-core/Cargo.toml";

use crate::test_fixtures::{
    manifest_dependencies, package_statics, production_code, workspace_dependencies,
    workspace_manifests,
};

/// Each way the production code of the core file `path` names a mode, a
/// grammar or a package.
fn core_source_violations(path: &str, text: &str, packages: &[&str]) -> Vec<String> {
    let code = production_code(text);
    let checks = [
        (
            "declares a mode or a package",
            r"\b(?:static|const)\s+\w+\s*:\s*&?\s*(?:'static\s+)?(?:\w+::)*(?:MajorMode|ModePackage)\b".to_owned(),
        ),
        ("names a mode", r"\b[A-Z][A-Z0-9_]*_MODE\b".to_owned()),
        ("names a grammar", r"\btree_sitter_[a-z0-9_]+\b".to_owned()),
        (
            "names a mode by its name",
            r#""(?:[a-z0-9-]+/)*[a-z0-9-]+-mode""#.to_owned(),
        ),
        (
            "names a package",
            format!(r"(?:&|\bpackages::)\s*(?:{})\b", packages.join("|")),
        ),
    ];
    checks
        .into_iter()
        .filter_map(|(what, pattern)| {
            let found = regex::Regex::new(&pattern).unwrap().find(&code)?;
            Some(format!("{path} {what}: {}", found.as_str()))
        })
        .collect()
}

/// Each dependency of the core manifest that is a grammar or the
/// application, in any dependency table.
fn core_manifest_violations(text: &str, workspace: &toml::Table) -> Vec<String> {
    manifest_violations(CORE_MANIFEST, text, workspace, &["peregrine"])
}

/// Each dependency of the manifest at `path` that is a grammar crate or one
/// of the `above` workspace crates, in any dependency table.
fn manifest_violations(
    path: &str,
    text: &str,
    workspace: &toml::Table,
    above: &[&str],
) -> Vec<String> {
    let mut violations = Vec::new();
    for dependency in manifest_dependencies(path, text, workspace) {
        let package = dependency.package;
        if package.starts_with("tree-sitter-") {
            violations.push(format!("{path} depends on a grammar: {package}"));
        }
        if above.contains(&package.as_str()) {
            violations.push(format!("{path} depends on {package}, above it"));
        }
    }
    violations
}

#[cfg_attr(
    pere_embed_test_corpus,
    ignore = "source scans require the build checkout"
)]
#[test]
fn pere_core_names_no_mode_grammar_or_package() {
    let packages = package_statics();
    assert!(packages.contains(&"ORG"), "{packages:?}");
    let sources = crate::test_fixtures::sources();
    assert!(
        sources
            .iter()
            .any(|(path, _)| *path == "crates/pere-core/src/lib.rs")
    );
    let mut violations: Vec<String> = sources
        .iter()
        .filter(|(path, _)| path.starts_with(CORE_SOURCES))
        .filter(|(path, _)| !crate::test_fixtures::is_test_only_source(path))
        .flat_map(|(path, text)| core_source_violations(path, text, &packages))
        .collect();
    let manifests = workspace_manifests();
    let (_, manifest) = manifests
        .iter()
        .find(|(path, _)| path == CORE_MANIFEST)
        .expect("the core manifest");
    let workspace = workspace_dependencies(&manifests[0].1);
    violations.extend(core_manifest_violations(manifest, &workspace));
    assert!(violations.is_empty(), "\n{}", violations.join("\n"));
}

#[test]
fn the_core_guard_catches_each_way_of_naming_a_mode_grammar_or_package() {
    let packages = package_statics();
    let path = "crates/pere-core/src/lib.rs";
    for planted in [
        "pub static ORG_MODE: MajorMode = MajorMode::BASE;",
        "static FALLBACK: &pere_core::mode::MajorMode = &X;",
        "pub static BASE: ModePackage = ModePackage::EMPTY;",
        "fn fallback() -> &'static MajorMode { &FUNDAMENTAL_MODE }",
        "let language = tree_sitter_rust::LANGUAGE;",
        "let name = Name::core(\"org-mode\");",
        "let name = \"core/fundamental-mode\";",
        "static LIST: &[&Package] = &[&ORG, &LANG];",
        "let lang = packages::LANG;",
    ] {
        assert!(
            !core_source_violations(path, planted, &packages).is_empty(),
            "missed: {planted}"
        );
    }
    for clean in [
        "pub struct MajorMode { pub name: Name }",
        "// The fallback is usually `core/fundamental-mode`.",
        "pub fn language(&self) -> tree_sitter::Language { (self.language)() }",
        "const BASE: Self = Self { name: Name::core(\"\") };",
        "#[cfg(test)]\nmod tests;\n",
    ] {
        assert_eq!(
            core_source_violations(path, clean, &packages),
            Vec::<String>::new(),
            "flagged: {clean}"
        );
    }
    let none = toml::Table::new();
    for planted in [
        "[dependencies]\ntree-sitter-rust = \"0.24\"\n",
        "[dev-dependencies]\nrust = { package = \"tree-sitter-rust\", version = \"0.24\" }\n",
        "[target.'cfg(unix)'.dependencies]\nperegrine = { path = \"../..\" }\n",
    ] {
        assert_eq!(
            core_manifest_violations(planted, &none).len(),
            1,
            "{planted}"
        );
    }
    let clean =
        "[dependencies]\ntree-sitter = \"0.25\"\npere-render = { path = \"../pere-render\" }\n";
    assert!(core_manifest_violations(clean, &none).is_empty());
    // Core inheriting a renamed grammar alias from the workspace.
    let workspace = workspace_dependencies(
        "[workspace.dependencies]\nrust_grammar = { package = \"tree-sitter-rust\", version = \"0.24\" }\n",
    );
    let inherited = "[dependencies]\nrust_grammar = { workspace = true }\n";
    assert_eq!(core_manifest_violations(inherited, &workspace).len(), 1);
}

/// The shared language engines' sources and manifest, by their checkout paths.
const SYNTAX_SOURCES: &str = "crates/pere-syntax/src/";
const SYNTAX_MANIFEST: &str = "crates/pere-syntax/Cargo.toml";

/// Each way the production code of the `pere-syntax` file `path` names a
/// language: a grammar crate, a mode other than the two ancestors it
/// declares, by its static or its name, or an icon face of a file type other
/// than the shared `other` face, by its constant or its name.
fn syntax_source_violations(path: &str, text: &str) -> Vec<String> {
    let code = production_code(text);
    let checks = [
        ("names a grammar", r"\btree_sitter_[a-z0-9_]+\b"),
        (
            "names a language mode",
            r"\b(?:[A-Z][A-Z0-9_]*_)?[A-Z][A-Z0-9]*_MODE\b",
        ),
        (
            "names a language mode by its name",
            r#""(?:[a-z0-9-]+/)*[a-z0-9-]+-mode""#,
        ),
        (
            "names a language icon face",
            r"\b(?:MODELINE_ICON|DIRECTORY_ENTRY)_[A-Z0-9_]+\b",
        ),
        (
            "names a language icon face by its name",
            r#""(?:mode-line-icon|directory-entry)-[a-z0-9-]+""#,
        ),
    ];
    checks
        .into_iter()
        .flat_map(|(what, pattern)| {
            regex::Regex::new(pattern)
                .unwrap()
                .find_iter(&code)
                .map(|found| found.as_str().to_owned())
                .filter(|found| {
                    !matches!(
                        found.as_str(),
                        "FUNDAMENTAL_MODE"
                            | "TEXT_MODE"
                            | "PROG_MODE"
                            | "\"fundamental-mode\""
                            | "\"text-mode\""
                            | "\"prog-mode\""
                            | "MODELINE_ICON_OTHER"
                            | "DIRECTORY_ENTRY_OTHER"
                            | "\"mode-line-icon-other\""
                            | "\"directory-entry-other\""
                    )
                })
                .map(move |found| format!("{path} {what}: {found}"))
                .collect::<Vec<_>>()
        })
        .collect()
}

/// `pere-syntax` holds the engines language modes fill and names no
/// language: no grammar crate, no language mode, and no dependency on the
/// language crate or the application.
#[cfg_attr(
    pere_embed_test_corpus,
    ignore = "source scans require the build checkout"
)]
#[test]
fn pere_syntax_names_no_language() {
    let sources = crate::test_fixtures::sources();
    assert!(
        sources
            .iter()
            .any(|(path, _)| *path == "crates/pere-syntax/src/lib.rs")
    );
    let mut violations: Vec<String> = sources
        .iter()
        .filter(|(path, _)| path.starts_with(SYNTAX_SOURCES))
        .filter(|(path, _)| !crate::test_fixtures::is_test_only_source(path))
        .flat_map(|(path, text)| syntax_source_violations(path, text))
        .collect();
    let manifests = workspace_manifests();
    let (_, manifest) = manifests
        .iter()
        .find(|(path, _)| path == SYNTAX_MANIFEST)
        .expect("the pere-syntax manifest");
    let workspace = workspace_dependencies(&manifests[0].1);
    violations.extend(manifest_violations(
        SYNTAX_MANIFEST,
        manifest,
        &workspace,
        &["peregrine", "pere-lang"],
    ));
    assert!(violations.is_empty(), "\n{}", violations.join("\n"));
}

#[test]
fn the_syntax_guard_catches_a_language() {
    let path = "crates/pere-syntax/src/lib.rs";
    for planted in [
        "let language = tree_sitter_rust::LANGUAGE;",
        "parent: Some(&RUST_MODE),",
        "let name = Name::core(\"python-mode\");",
        "face: MODELINE_ICON_PYTHON,",
        "listing: DIRECTORY_ENTRY_GO,",
        "MODELINE_ICON_GO \"mode-line-icon-go\" = own(fg(0, 173, 216));",
        "DIRECTORY_ENTRY_PYTHON \"directory-entry-python\" = inherits(X, SAME);",
    ] {
        assert!(
            !syntax_source_violations(path, planted).is_empty(),
            "missed: {planted}"
        );
    }
    for clean in [
        "pub static PROG_MODE: MajorMode = MajorMode { parent: Some(&FUNDAMENTAL_MODE) };",
        "name: Name::core(\"prog-mode\"),",
        "face: MODELINE_ICON_OTHER, listing: DIRECTORY_ENTRY_OTHER,",
        "MODELINE_ICON_OTHER \"mode-line-icon-other\" = own(fg(164, 164, 164));",
        "pub fn language(&self) -> tree_sitter::Language { (self.language)() }",
    ] {
        assert_eq!(
            syntax_source_violations(path, clean),
            Vec::<String>::new(),
            "flagged: {clean}"
        );
    }
    let none = toml::Table::new();
    for planted in [
        "[dependencies]\ntree-sitter-rust = \"0.24\"\n",
        "[dependencies]\npere-lang = { path = \"../pere-lang\" }\n",
    ] {
        assert_eq!(
            manifest_violations(SYNTAX_MANIFEST, planted, &none, &["peregrine", "pere-lang"]).len(),
            1,
            "{planted}"
        );
    }
}

/// The mode crates the binary lists and the viewer library reaches only in
/// its tests.
const MODE_CRATES: &[&str] = &["pere-lang", "pere-modes"];

/// Each way the production code of the viewer library file `path` names a
/// mode crate or a grammar crate.
fn viewer_source_violations(path: &str, text: &str) -> Vec<String> {
    let code = production_code(text);
    regex::Regex::new(r"\bpere_lang\b|\bpere_modes\b|\btree_sitter_[a-z0-9_]+\b")
        .unwrap()
        .find_iter(&code)
        .map(|found| format!("{path} names a mode crate or grammar: {}", found.as_str()))
        .collect()
}

/// Each dependency of the application manifest outside its tests on a mode
/// crate or a grammar crate.
fn viewer_manifest_violations(text: &str, workspace: &toml::Table) -> Vec<String> {
    manifest_dependencies("Cargo.toml", text, workspace)
        .into_iter()
        .filter(|dependency| !dependency.table.ends_with("dev-dependencies"))
        .filter(|dependency| {
            MODE_CRATES.contains(&dependency.package.as_str())
                || dependency.package.starts_with("tree-sitter-")
        })
        .map(|dependency| {
            format!(
                "Cargo.toml [{}] depends on {}",
                dependency.table, dependency.package
            )
        })
        .collect()
}

/// The viewer library reaches the mode crates only in its tests, so a
/// language or base mode edit rebuilds that crate and relinks the binary,
/// never the library: its production code names no mode crate
/// (`pere_lang`, `pere_modes`) and no grammar crate, and its manifest has
/// them only as development dependencies.
#[cfg_attr(
    pere_embed_test_corpus,
    ignore = "source scans require the build checkout"
)]
#[test]
fn the_viewer_library_names_no_mode_crate() {
    let sources = crate::test_fixtures::sources();
    let mut violations: Vec<String> = sources
        .iter()
        .filter(|(path, _)| path.starts_with("src/"))
        .filter(|(path, _)| !crate::test_fixtures::is_test_only_source(path))
        .flat_map(|(path, text)| viewer_source_violations(path, text))
        .collect();
    let manifests = workspace_manifests();
    let workspace = workspace_dependencies(&manifests[0].1);
    violations.extend(viewer_manifest_violations(&manifests[0].1, &workspace));
    assert!(violations.is_empty(), "\n{}", violations.join("\n"));
}

#[test]
fn the_viewer_guard_catches_a_mode_crate() {
    let path = "src/tui.rs";
    for planted in [
        "use pere_lang::modes::RUST_MODE;",
        "use pere_modes::modes::CONF_MODE;",
        "let language = tree_sitter_rust::LANGUAGE;",
    ] {
        assert!(
            !viewer_source_violations(path, planted).is_empty(),
            "missed: {planted}"
        );
    }
    let test_only = "fn f() {}\n#[cfg(test)]\nmod tests { use pere_lang::LANG; }\n";
    assert!(viewer_source_violations(path, test_only).is_empty());
    let none = toml::Table::new();
    for planted in [
        "[dependencies]\npere-lang = { path = \"crates/pere-lang\" }\n",
        "[dependencies]\npere-modes = { path = \"crates/pere-modes\" }\n",
        "[dependencies]\ntree-sitter-rust = \"0.24\"\n",
    ] {
        assert_eq!(
            viewer_manifest_violations(planted, &none).len(),
            1,
            "{planted}"
        );
    }
    let dev = "[dev-dependencies]\npere-lang = { path = \"crates/pere-lang\" }\n";
    assert!(viewer_manifest_violations(dev, &none).is_empty());
}

const MODES_MANIFEST: &str = "crates/pere-modes/Cargo.toml";

/// `pere-modes` holds modes that a bundled bat syntax highlights, so it
/// links no grammar crate, and as a sibling of the language crate it
/// depends on neither that crate nor the application.
#[test]
fn pere_modes_links_no_grammar() {
    let manifests = workspace_manifests();
    let (_, manifest) = manifests
        .iter()
        .find(|(path, _)| path == MODES_MANIFEST)
        .expect("the pere-modes manifest");
    let workspace = workspace_dependencies(&manifests[0].1);
    let violations = manifest_violations(
        MODES_MANIFEST,
        manifest,
        &workspace,
        &["peregrine", "pere-lang"],
    );
    assert!(violations.is_empty(), "\n{}", violations.join("\n"));
    let none = toml::Table::new();
    for planted in [
        "[dependencies]\ntree-sitter-rust = \"0.24\"\n",
        "[dependencies]\npere-lang = { path = \"../pere-lang\" }\n",
        "[dev-dependencies]\nviewer = { package = \"peregrine\", path = \"../..\" }\n",
    ] {
        assert_eq!(
            manifest_violations(MODES_MANIFEST, planted, &none, &["peregrine", "pere-lang"]).len(),
            1,
            "{planted}"
        );
    }
}
