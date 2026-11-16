//! `pere-core` names no mode, grammar or package: it holds the interfaces
//! that mode packages fill, so a new mode or package never edits it (window
//! plan, `decision-modes-outside-core`).

/// The core crate's sources and manifest, by their checkout paths.
const CORE_SOURCES: &str = "crates/pere-core/src/";
const CORE_MANIFEST: &str = "crates/pere-core/Cargo.toml";

/// The package statics the mode packages declare (`pub static ORG:
/// ModePackage`), which core may not name.
fn package_names() -> Vec<String> {
    let declaration = regex::Regex::new(r"\bstatic\s+(\w+)\s*:\s*ModePackage\b").unwrap();
    declaration
        .captures_iter(include_str!("../packages.rs"))
        .map(|capture| capture[1].to_owned())
        .collect()
}

/// Each way the production code of the core file `path` names a mode, a
/// grammar or a package.
fn core_source_violations(path: &str, text: &str, packages: &[String]) -> Vec<String> {
    let code = crate::test_fixtures::production_part(text)
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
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
fn core_manifest_violations(text: &str) -> Vec<String> {
    const TABLES: [&str; 3] = ["dependencies", "dev-dependencies", "build-dependencies"];
    let parsed: toml::Table = text.parse().expect("core manifest parses");
    let mut tables: Vec<&toml::Value> =
        TABLES.iter().filter_map(|kind| parsed.get(*kind)).collect();
    if let Some(targets) = parsed.get("target").and_then(toml::Value::as_table) {
        for target in targets.values() {
            tables.extend(TABLES.iter().filter_map(|kind| target.get(*kind)));
        }
    }
    let mut violations = Vec::new();
    for table in tables.iter().filter_map(|table| table.as_table()) {
        for (key, spec) in table {
            let package = spec
                .get("package")
                .and_then(toml::Value::as_str)
                .unwrap_or(key);
            if package.starts_with("tree-sitter-") {
                violations.push(format!("{CORE_MANIFEST} depends on a grammar: {package}"));
            }
            if package == "peregrine" {
                violations.push(format!("{CORE_MANIFEST} depends on the application"));
            }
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
    let packages = package_names();
    assert!(packages.iter().any(|name| name == "ORG"), "{packages:?}");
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
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let manifest = std::fs::read_to_string(root.join(CORE_MANIFEST)).unwrap();
    violations.extend(core_manifest_violations(&manifest));
    assert!(violations.is_empty(), "\n{}", violations.join("\n"));
}

#[test]
fn the_core_guard_catches_each_way_of_naming_a_mode_grammar_or_package() {
    let packages = package_names();
    let path = "crates/pere-core/src/lib.rs";
    for planted in [
        "pub static ORG_MODE: MajorMode = MajorMode::BASE;",
        "static FALLBACK: &crate::mode::MajorMode = &X;",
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
    for planted in [
        "[dependencies]\ntree-sitter-rust = \"0.24\"\n",
        "[dev-dependencies]\nrust = { package = \"tree-sitter-rust\", version = \"0.24\" }\n",
        "[target.'cfg(unix)'.dependencies]\nperegrine = { path = \"../..\" }\n",
    ] {
        assert_eq!(core_manifest_violations(planted).len(), 1, "{planted}");
    }
    let clean =
        "[dependencies]\ntree-sitter = \"0.25\"\npere-render = { path = \"../pere-render\" }\n";
    assert!(core_manifest_violations(clean).is_empty());
}
