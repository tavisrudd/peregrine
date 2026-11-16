//! `pere-core` names no mode, grammar or package: it holds the interfaces
//! that mode packages fill, so a new mode or package never edits it (window
//! plan, `decision-modes-outside-core`).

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
    let mut violations = Vec::new();
    for dependency in manifest_dependencies(CORE_MANIFEST, text, workspace) {
        let package = dependency.package;
        if package.starts_with("tree-sitter-") {
            violations.push(format!("{CORE_MANIFEST} depends on a grammar: {package}"));
        }
        if package == "peregrine" {
            violations.push(format!("{CORE_MANIFEST} depends on the application"));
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
