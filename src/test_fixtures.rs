//! Test-only fixture files embedded in the test executable.
//!
//! A test that read its fixtures through `CARGO_MANIFEST_DIR` or the working
//! directory failed when the executable ran away from the checkout it was
//! built in, as a retained control test executable does. `fixture!` embeds a
//! repository file at compile time, and `FixtureDir` writes embedded files to
//! a fresh temporary directory that is removed when it is dropped. Source scans
//! and the ordinary Org corpus read the checkout; retention embeds the Org snapshot.

use crate::document::literals::{LiteralKind, LiteralSpan, Literals};
use crate::paths::install_listing_visibility;
use crate::position::Snapshot;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use tree_sitter::Parser;
use tree_sitter_rust::LANGUAGE;

/// `fixture!("tests/fixtures/x.org")` is `(path, contents)` for that
/// repository-relative path, with the contents embedded at compile time.
macro_rules! fixture {
    ($path:literal) => {
        (
            $path,
            include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/", $path)) as &[u8],
        )
    };
}
pub(crate) use fixture;

/// Directory of the pinned deep-open source fixtures (`big.rs`, `huge.rs`,
/// `mode.rs`) that `scripts/deep_open_timing.py` writes when they are missing:
/// `PERE_ORACLE_DIR` if set, else `$PERE_FIXTURE_CACHE/deep-open-timing`, else
/// `$HOME/.cache/peregrine-fixtures/deep-open-timing`.
pub(crate) fn deep_open_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("PERE_ORACLE_DIR") {
        return PathBuf::from(dir);
    }
    let cache = match std::env::var_os("PERE_FIXTURE_CACHE").filter(|dir| !dir.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => {
            PathBuf::from(std::env::var_os("HOME").expect("HOME")).join(".cache/peregrine-fixtures")
        }
    };
    cache.join("deep-open-timing")
}

/// The binary's packages followed by the test-only tally package.
const BINARY_PACKAGES: &[&pere_core::mode::ModePackage] = {
    use crate::mode::packages;
    include!("../crates/pere-bin/src/application_packages.rs")
};

pub(crate) static APPLICATION_PACKAGES: &[&pere_core::mode::ModePackage] = &{
    let mut packages = [&crate::mode::TEST_TALLY; BINARY_PACKAGES.len() + 1];
    let mut index = 0;
    while index < BINARY_PACKAGES.len() {
        packages[index] = BINARY_PACKAGES[index];
        index += 1;
    }
    packages
};

/// [`CATALOG`]'s value, a constant so its roles are checked when the tests
/// are built.
const FIXTURE_CATALOG: pere_core::mode::Catalog =
    pere_core::mode::Catalog::new(APPLICATION_PACKAGES);

/// The catalog tests use wherever the application passes its own: built from
/// [`APPLICATION_PACKAGES`], with no extension modes. Building it composes
/// its package faces into every thread's default theme once, as the binary
/// does at start-up, so no test sees a different default by test order.
pub(crate) static CATALOG: std::sync::LazyLock<pere_core::mode::Catalog> =
    std::sync::LazyLock::new(|| {
        crate::faces::install(catalog_faces_theme(&FIXTURE_CATALOG));
        install_listing_visibility(&FIXTURE_CATALOG);
        FIXTURE_CATALOG
    });

/// The default theme composed with `catalog`'s package faces.
fn catalog_faces_theme(catalog: &pere_core::mode::Catalog) -> &'static crate::faces::ResolvedTheme {
    let layout = crate::faces::FaceLayout::of(catalog.package_faces());
    crate::faces::resolve(&layout, &[])
}

/// [`CATALOG`] as the shared snapshot sessions and requests hold.
pub(crate) fn catalog() -> std::sync::Arc<pere_core::mode::Catalog> {
    std::sync::Arc::new(CATALOG.clone())
}

/// Makes the default theme composed with [`CATALOG`]'s package faces active
/// on this test thread, which a test that swapped its own theme returns to;
/// returns its generation.
pub(crate) fn activate_catalog_faces() -> u64 {
    let table = catalog_faces_theme(&CATALOG);
    crate::faces::install_on_this_thread(table);
    table.generation()
}

/// Cross-layer scanner, renderer and TAB drawer counterexample.
pub(crate) const GENERIC_DRAWER_ITEMS: &str =
    "* H\n- outer\n  :PROPERTIES:\n  - inner\n    more\n    :END:\n    - after\n";

/// Protected heading/property syntax, shared by structural facts and TAB tests.
pub(crate) fn protected_syntax_projection() -> crate::document::prepared_text::Projection<'static> {
    let source = ":PROPERTIES:\n:ID: file\n:END:\n* Fake\n:PROPERTIES:\n:ID: fake\n:END:\n* Real\n:PROPERTIES:\n:ID: hidden-key\n:CUSTOM_ID: real\n:END:\n* Other\n:PROPERTIES:\n:ID: hidden-drawer\n:END:\n* Root\n* Literal body\n";
    let spans = [
        "* Fake",
        ":ID: hidden-key",
        ":PROPERTIES:",
        "* Literal body",
    ];
    let mut ranges = Vec::new();
    for (index, needle) in spans.iter().enumerate() {
        let start = if index == 2 {
            source.rfind(needle).unwrap()
        } else {
            source.find(needle).unwrap()
        };
        ranges.push(LiteralSpan {
            start,
            end: start + needle.len(),
            kind: LiteralKind::Text,
        });
    }
    ranges.sort_by_key(|span| span.start);
    let mut projection =
        crate::document::prepared_text::Projection::plain(std::borrow::Cow::Borrowed(source));
    projection.literals = Literals::new(ranges);
    projection
}

/// Rust sources from the checkout, shared by all source-scanning tests.
pub(crate) fn sources() -> &'static [(&'static str, &'static str)] {
    static FILES: OnceLock<Vec<(String, String)>> = OnceLock::new();
    static SOURCES: OnceLock<Vec<(&str, &str)>> = OnceLock::new();
    let files = FILES.get_or_init(|| {
        load_checkout_sources(
            Path::new(env!("CARGO_MANIFEST_DIR")),
            cfg!(pere_embed_test_corpus),
        )
    });
    SOURCES.get_or_init(|| {
        files
            .iter()
            .map(|(path, text)| (path.as_str(), text.as_str()))
            .collect()
    })
}

/// Read one file from the same checkout as the source scans.
pub(crate) fn checkout_fixture(path: &'static str) -> (&'static str, Vec<u8>) {
    require_checkout(cfg!(pere_embed_test_corpus));
    (
        path,
        read_checkout_file(Path::new(env!("CARGO_MANIFEST_DIR")), Path::new(path)),
    )
}

fn read_checkout_file(root: &Path, path: &Path) -> Vec<u8> {
    std::fs::read(root.join(path)).expect("read checkout file")
}

fn require_checkout(retained: bool) {
    assert!(!retained, "source scans require the build checkout");
}

fn load_checkout_sources(root: &Path, retained: bool) -> Vec<(String, String)> {
    require_checkout(retained);
    fn visit(root: &Path, dir: &Path, files: &mut Vec<(String, String)>) {
        for entry in std::fs::read_dir(dir).expect("read source directory") {
            let path = entry.expect("source entry").path();
            if path.is_dir() {
                visit(root, &path, files);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                let relative = path.strip_prefix(root).expect("source under checkout");
                files.push((
                    relative.to_str().expect("UTF-8 source path").to_owned(),
                    String::from_utf8(read_checkout_file(root, relative))
                        .expect("UTF-8 source file"),
                ));
            }
        }
    }
    let mut files = Vec::new();
    visit(root, &root.join("src"), &mut files);
    for entry in std::fs::read_dir(root.join("crates")).expect("read workspace crates") {
        let dir = entry.expect("workspace crate entry").path().join("src");
        if dir.is_dir() {
            visit(root, &dir, &mut files);
        }
    }
    files.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    files
}

/// Source files that are entirely test-only, so the source scans (the mode
/// loader's and the import-direction guard) skip them.
pub(crate) const TEST_ONLY_SOURCES: &[&str] = &[
    "src/import_guard.rs",
    "src/org_corpus.rs",
    "src/test_fixtures.rs",
    "src/query/provider/tests.rs",
    "src/directory/tests.rs",
    "src/tui/alloc_regression.rs",
    "src/tui/cursor_tests.rs",
    "src/tui/source_view/scroll_harness.rs",
    "src/ts_highlight/generator.rs",
    "src/tui/source_view/highlight/ts_colour/oracle.rs",
    "src/tui/source_view/wake_tests.rs",
];

/// Remove registered test modules while retaining the rest of the source and
/// its line numbers. Tree-sitter matches braces without counting those inside
/// strings or comments.
pub(crate) fn production_part(text: &str) -> String {
    let marker = regex::Regex::new(
        r"#\[cfg\(test\)\]\s*(?:mod\s+tests|pub\(crate\)\s+mod\s+test_provider)\s*[;{]",
    )
    .unwrap();
    if !marker.is_match(text) {
        return text.to_owned();
    }
    let mut parser = Parser::new();
    parser.set_language(&LANGUAGE.into()).unwrap();
    let tree = parser.parse(text, None).expect("parse Rust source");
    let mut result = text.as_bytes().to_vec();
    for found in marker.find_iter(text) {
        let Some(mut attribute) = tree
            .root_node()
            .descendant_for_byte_range(found.start(), found.start() + 1)
        else {
            continue;
        };
        while attribute.kind() != "attribute_item" {
            let Some(parent) = attribute.parent() else {
                break;
            };
            attribute = parent;
        }
        if attribute.kind() != "attribute_item" || attribute.start_byte() != found.start() {
            continue;
        }
        let Some(item) = attribute
            .next_named_sibling()
            .filter(|node| node.kind() == "mod_item")
        else {
            continue;
        };
        let end = item.end_byte();
        for byte in &mut result[found.start()..end] {
            if *byte != b'\n' && *byte != b'\r' {
                *byte = b' ';
            }
        }
    }
    String::from_utf8(result).unwrap()
}

/// Remove actual Rust comments from production code without changing strings,
/// byte positions or line boundaries.
pub(crate) fn production_code(text: &str) -> String {
    let code = production_part(text);
    let mut parser = Parser::new();
    parser
        .set_language(&LANGUAGE.into())
        .expect("Rust grammar loads");
    let tree = parser.parse(&code, None).expect("Rust source parses");
    let mut result = code.as_bytes().to_vec();
    let mut pending = vec![tree.root_node()];
    while let Some(node) = pending.pop() {
        if matches!(node.kind(), "line_comment" | "block_comment") {
            for byte in &mut result[node.byte_range()] {
                if *byte != b'\n' && *byte != b'\r' {
                    *byte = b' ';
                }
            }
        } else {
            let mut cursor = node.walk();
            pending.extend(node.named_children(&mut cursor));
        }
    }
    String::from_utf8(result).expect("comments replaced with ASCII spaces")
}

/// The sources that declare the application's mode packages.
pub(crate) const PACKAGE_SOURCES: &[(&str, &str)] = &[
    ("src/mode/packages.rs", include_str!("mode/packages.rs")),
    (
        "crates/pere-syntax/src/prog.rs",
        include_str!("../crates/pere-syntax/src/prog.rs"),
    ),
    (
        "crates/pere-lang/src/lib.rs",
        include_str!("../crates/pere-lang/src/lib.rs"),
    ),
    (
        "crates/pere-modes/src/lib.rs",
        include_str!("../crates/pere-modes/src/lib.rs"),
    ),
];

/// The names of the package statics the mode packages declare
/// (`pub static ORG: ModePackage`), which the package guards look for.
pub(crate) fn package_statics() -> Vec<&'static str> {
    PACKAGE_SOURCES
        .iter()
        .flat_map(|(_, text)| package_statics_in(text))
        .collect()
}

/// The names of the package statics `text` declares.
pub(crate) fn package_statics_in(text: &'static str) -> Vec<&'static str> {
    let declaration = regex::Regex::new(r"\bstatic\s+(\w+)\s*:\s*ModePackage\b").unwrap();
    declaration
        .captures_iter(text)
        .map(|capture| capture.get(1).unwrap().as_str())
        .collect()
}

/// The workspace manifests from the checkout, as `(path, text)` with the
/// path relative to the workspace root: the root `Cargo.toml` first, then
/// each `crates/*/Cargo.toml`.
pub(crate) fn workspace_manifests() -> Vec<(String, String)> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let read = |path: &Path| std::fs::read_to_string(path).expect("read manifest");
    let mut manifests = vec![("Cargo.toml".to_owned(), read(&root.join("Cargo.toml")))];
    let mut crates = Vec::new();
    for entry in std::fs::read_dir(root.join("crates")).expect("read workspace crates") {
        let path = entry
            .expect("workspace crate entry")
            .path()
            .join("Cargo.toml");
        if path.is_file() {
            let relative = path.strip_prefix(root).unwrap().to_str().unwrap();
            crates.push((relative.to_owned(), read(&path)));
        }
    }
    crates.sort_unstable();
    manifests.extend(crates);
    manifests
}

/// One dependency a manifest declares.
pub(crate) struct ManifestDependency {
    /// Its table as Cargo spells it (`dev-dependencies`, or
    /// `target.'cfg(unix)'.dependencies`).
    pub(crate) table: String,
    /// The package it names: the `package =` rename, else its key.
    pub(crate) package: String,
    /// Its `path =`, relative to the workspace root and normalized, when it
    /// has one inside the workspace (empty for the root itself).
    pub(crate) path: Option<PathBuf>,
}

/// The package name `manifest`'s `[package]` table declares, if any.
pub(crate) fn manifest_package(manifest: &str, text: &str) -> Option<String> {
    let parsed: toml::Table = text
        .parse()
        .unwrap_or_else(|error| panic!("{manifest}: {error}"));
    parsed
        .get("package")
        .and_then(|package| package.get("name"))
        .and_then(toml::Value::as_str)
        .map(str::to_owned)
}

/// The root manifest's `[workspace.dependencies]`, which a member's
/// `name.workspace = true` inherits; empty when it has none.
pub(crate) fn workspace_dependencies(root: &str) -> toml::Table {
    let parsed: toml::Table = root
        .parse()
        .unwrap_or_else(|error| panic!("Cargo.toml: {error}"));
    parsed
        .get("workspace")
        .and_then(|workspace| workspace.get("dependencies"))
        .and_then(toml::Value::as_table)
        .cloned()
        .unwrap_or_default()
}

/// Every dependency of the manifest at `manifest` (a path relative to the
/// workspace root), in its normal, development and build tables and in each
/// target's. An inherited dependency (`workspace = true`) resolves against
/// `workspace` ([`workspace_dependencies`]): its package rename and its path,
/// relative to the root, are the workspace entry's.
pub(crate) fn manifest_dependencies(
    manifest: &str,
    text: &str,
    workspace: &toml::Table,
) -> Vec<ManifestDependency> {
    const TABLES: [&str; 3] = ["dependencies", "dev-dependencies", "build-dependencies"];
    let parsed: toml::Table = text
        .parse()
        .unwrap_or_else(|error| panic!("{manifest}: {error}"));
    let crate_dir = Path::new(manifest).parent().unwrap_or(Path::new(""));
    let mut tables: Vec<(String, &toml::Value)> = TABLES
        .iter()
        .filter_map(|kind| Some(((*kind).to_owned(), parsed.get(*kind)?)))
        .collect();
    if let Some(targets) = parsed.get("target").and_then(toml::Value::as_table) {
        for (target, target_tables) in targets {
            for kind in TABLES {
                if let Some(table) = target_tables.get(kind) {
                    tables.push((format!("target.'{target}'.{kind}"), table));
                }
            }
        }
    }
    let mut dependencies = Vec::new();
    for (label, table) in tables {
        for (key, spec) in table.as_table().into_iter().flatten() {
            let inherited = spec.get("workspace").and_then(toml::Value::as_bool) == Some(true);
            let (spec, base) = if inherited {
                let entry = workspace
                    .get(key)
                    .unwrap_or_else(|| panic!("{manifest}: {key} is not a workspace dependency"));
                (entry, Path::new(""))
            } else {
                (spec, crate_dir)
            };
            dependencies.push(ManifestDependency {
                table: label.clone(),
                package: spec
                    .get("package")
                    .and_then(toml::Value::as_str)
                    .unwrap_or(key)
                    .to_owned(),
                path: spec
                    .get("path")
                    .and_then(toml::Value::as_str)
                    .and_then(|path| normalized_in_workspace(&base.join(path))),
            });
        }
    }
    dependencies
}

/// `path`, relative to the workspace root, with `..` resolved; `None` when it
/// leaves the workspace.
fn normalized_in_workspace(path: &Path) -> Option<PathBuf> {
    let mut parts: Vec<&std::ffi::OsStr> = Vec::new();
    for component in path.components() {
        match component {
            std::path::Component::ParentDir => {
                parts.pop()?;
            }
            std::path::Component::Normal(part) => parts.push(part),
            _ => {}
        }
    }
    Some(parts.iter().collect())
}

/// Whether `path` is the TUI's test module or one of its suites: under
/// `src/tui/tests/` (or `src/tui/tests.rs` itself), while the TUI root
/// registers `tests` only under `#[cfg(test)]`. Without that
/// registration the files are production, and the source scans (the mode
/// loader's and the face table's guards) check them.
pub(crate) fn is_tui_test_suite(path: &str, sources: &[(&str, &str)]) -> bool {
    let test_only = sources
        .iter()
        .find(|(root, _)| *root == "src/tui.rs")
        .is_some_and(|(_, root)| root.contains("\n#[cfg(test)]\nmod tests;\n"));
    test_only && (path == "src/tui/tests.rs" || path.starts_with("src/tui/tests/"))
}

/// Whether `path` holds only test code, so the source scans skip it: a file in
/// `TEST_ONLY_SOURCES`, a TUI test suite, or a file of a test-only module
/// (see `test_module_owner`).
pub(crate) fn is_test_only_source(path: &str) -> bool {
    TEST_ONLY_SOURCES.contains(&path)
        || is_tui_test_suite(path, sources())
        || test_module_owner(path).is_some()
}

/// The production file that declares the test-only module `path` belongs to,
/// or `None` when `path` is not part of one. A production file declares a test
/// module with a top-level `#[cfg(test)] mod name;` (or `#[cfg(all(test, ..))]`,
/// with any other attributes, `#[path]` included); the module's file and every
/// file below the module's directory belong to it.
pub(crate) fn test_module_owner(path: &str) -> Option<&'static str> {
    static OWNERS: OnceLock<Vec<(&'static str, &'static str)>> = OnceLock::new();
    OWNERS
        .get_or_init(|| test_module_owners(sources()))
        .iter()
        .find(|(file, _)| *file == path)
        .map(|(_, owner)| *owner)
}

fn test_module_owners(
    sources: &[(&'static str, &'static str)],
) -> Vec<(&'static str, &'static str)> {
    let mut parents: Vec<_> = sources.iter().collect();
    // Shallow files first, so a module's outermost test declaration owns it.
    parents.sort_by_key(|(path, _)| path.matches('/').count());
    let mut owners: Vec<(&'static str, &'static str)> = Vec::new();
    for &(parent, text) in parents {
        if owners.iter().any(|(file, _)| *file == parent) {
            continue;
        }
        for (name, path_attribute) in test_module_declarations(text) {
            let directory = parent.rsplit_once('/').map_or_default(|(dir, _)| dir);
            let file = match path_attribute {
                Some(relative) => format!("{directory}/{relative}"),
                None => format!("{}/{name}.rs", module_directory(parent)),
            };
            let below = format!("{}/", file.trim_end_matches(".rs").trim_end_matches("/mod"));
            for &(candidate, _) in sources {
                if (candidate == file || candidate.starts_with(&below))
                    && !owners.iter().any(|(owned, _)| *owned == candidate)
                {
                    owners.push((candidate, parent));
                }
            }
        }
    }
    owners
}

/// The directory a file's `mod name;` children live in: beside a crate root
/// or `mod.rs`, otherwise in the directory named after the file.
fn module_directory(path: &str) -> String {
    let (directory, file) = path.rsplit_once('/').unwrap_or(("", path));
    let crate_root = directory.ends_with("src") && matches!(file, "main.rs" | "lib.rs");
    if crate_root || file == "mod.rs" {
        directory.to_owned()
    } else {
        path.trim_end_matches(".rs").to_owned()
    }
}

/// The top-level `#[cfg(test)] mod name;` declarations of `text`, each with
/// its `#[path]` attribute.
fn test_module_declarations(text: &str) -> Vec<(&str, Option<&str>)> {
    let mut found = Vec::new();
    let (mut test, mut path) = (false, None);
    for line in text.lines() {
        if line.starts_with("#[") {
            test |= line.starts_with("#[cfg(test)]") || line.starts_with("#[cfg(all(test,");
            if let Some(rest) = line.strip_prefix("#[path = \"") {
                path = rest.split('"').next();
            }
            continue;
        }
        if line.starts_with("///") {
            continue;
        }
        let item = if line.starts_with("pub(") {
            line.split_once(") ").map_or(line, |(_, item)| item)
        } else {
            line.strip_prefix("pub ").unwrap_or(line)
        };
        if test
            && let Some(name) = item
                .strip_prefix("mod ")
                .and_then(|rest| rest.strip_suffix(';'))
        {
            found.push((name, path));
        }
        (test, path) = (false, None);
    }
    found
}

const EMBEDDED_ORG_FILES: Option<&[(&str, &[u8])]> =
    include!(concat!(env!("OUT_DIR"), "/org_corpus.rs"));

fn load_org_files(root: &Path, embedded: Option<&[(&str, &[u8])]>) -> Vec<(String, Vec<u8>)> {
    if let Some(embedded) = embedded {
        return embedded
            .iter()
            .map(|(path, bytes)| ((*path).to_owned(), bytes.to_vec()))
            .collect();
    }
    assert!(
        root.is_dir(),
        "live Org corpus checkout is missing: {root:?}"
    );
    crate::org_corpus::files(root)
        .into_iter()
        .map(|path| {
            let bytes = std::fs::read(&path).expect("read live Org corpus file");
            let relative = path.strip_prefix(root).expect("Org corpus path under root");
            (
                relative.to_str().expect("UTF-8 Org corpus path").to_owned(),
                bytes,
            )
        })
        .collect()
}

/// The complete corpus, read once per test process. Ordinary tests load the
/// current checkout; retained tests use the snapshot requested by retain-bin.sh.
pub(crate) fn org_files() -> impl Iterator<Item = (&'static str, &'static [u8])> {
    static FILES: OnceLock<Vec<(String, Vec<u8>)>> = OnceLock::new();
    FILES
        .get_or_init(|| load_org_files(Path::new(env!("CARGO_MANIFEST_DIR")), EMBEDDED_ORG_FILES))
        .iter()
        .map(|(path, bytes)| (path.as_str(), bytes.as_slice()))
}

// The worktree regression supplies the two marker sets and invokes this test
// explicitly on each resulting executable, including the live-corpus case.
#[test]
#[ignore = "run by scripts/test_fixture_worktrees.py"]
fn worktree_fixture_provenance() {
    let expected = std::env::var("PERE_FIXTURE_EXPECTED").expect("fixture arm");
    let peer = if expected == "a" { "b" } else { "a" };
    let source = |arm: &str| {
        sources().iter().any(|(path, text)| {
            *path == format!("src/render/c323_{arm}.rs")
                && text.contains(&format!("source marker {arm}"))
        })
    };
    let org = |arm: &str| {
        org_files().any(|(path, bytes)| {
            path == format!("c323_{arm}.org")
                && String::from_utf8_lossy(bytes).contains(&format!("Org marker {arm}"))
        })
    };
    if !cfg!(pere_embed_test_corpus) {
        assert_eq!((source(&expected), source(peer)), (true, false));
    }
    assert_eq!((org(&expected), org(peer)), (true, false));
}

/// Whether `dir` is a test fixture: under the temporary directory, or under
/// `/dev/null`, which no write can reach.
fn is_fixture_directory(dir: &Path) -> bool {
    dir.starts_with(fixture_temp_root())
        || dir.starts_with(std::env::temp_dir())
        || dir.starts_with("/dev/null")
}

/// A test process never uses the user's own state or config directory: a
/// viewer started there would save its `M-x` history, logs and faces in
/// them and read the user's configuration. Startup drops each directory
/// that is not a fixture, so the session saves and reads nothing there.
/// `run_isolated` gives each child fixture directories unless the test
/// names its own; a test that saves state names fixture directories.
pub(crate) fn drop_user_directories(state: &mut Option<PathBuf>, config: &mut Option<PathBuf>) {
    for dir in [state, config] {
        if dir.as_deref().is_some_and(|dir| !is_fixture_directory(dir)) {
            *dir = None;
        }
    }
}

/// Execute a process-global fixture alone (`pere_test_support::run_isolated`).
#[cfg(not(target_os = "wasi"))]
pub(crate) fn run_isolated(test: &str, configure: impl FnOnce(&mut std::process::Command)) -> bool {
    pere_test_support::run_isolated(test, configure)
}

/// Wait only for availability; preserve the polled value, including any error.
pub(crate) fn poll_until<T>(poll: impl FnMut() -> Option<T>, label: &str) -> T {
    poll_until_within(poll, label, std::time::Duration::from_secs(10))
}

/// [`poll_until`] with its own bound. The bound only turns a hang into a
/// failure; a test must not depend on it for timing.
pub(crate) fn poll_until_within<T>(
    mut poll: impl FnMut() -> Option<T>,
    label: &str,
    within: std::time::Duration,
) -> T {
    let deadline = std::time::Instant::now() + within;
    loop {
        if let Some(value) = poll() {
            return value;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "{label} did not finish"
        );
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

/// Atomically replace a fixture's inode while retaining its observed mtime.
/// Call inside the injected race when testing descriptor/path disagreement.
pub(crate) fn replace_preserving_mtime(path: &Path, bytes: &[u8], modified: std::time::SystemTime) {
    use std::io::Write;
    let mut replacement = tempfile::NamedTempFile::new_in(path.parent().unwrap()).unwrap();
    replacement.write_all(bytes).unwrap();
    replacement
        .as_file()
        .set_times(std::fs::FileTimes::new().set_modified(modified))
        .unwrap();
    replacement.persist(path).unwrap();
}

/// Run a display fixture with its physical temporary base as HOME, so the
/// same visible geometry is available regardless of the caller's TMPDIR.
#[cfg(not(target_os = "wasi"))]
pub(crate) fn run_with_fixture_home(test: &str) -> bool {
    run_isolated(test, |command| {
        command.env("HOME", fixture_temp_root());
    })
}

pub(crate) use pere_test_support::{FixtureDir, fixture_temp_root};
#[cfg(unix)]
pub(crate) use pere_test_support::{
    executable::{InheritedWriter, publish_executable},
    open_test_pty, socket_fixture, test_pty_stdio,
};

/// A key press event, as the terminal reader yields it.
pub(crate) fn key(
    code: crossterm::event::KeyCode,
    modifiers: crossterm::event::KeyModifiers,
) -> crossterm::event::Event {
    crossterm::event::Event::Key(crossterm::event::KeyEvent::new(code, modifiers))
}

/// A writer that accepts every write and counts the writes and flushes.
#[derive(Default)]
pub(crate) struct CountingWriter {
    pub(crate) writes: usize,
    pub(crate) flushes: usize,
}

impl std::io::Write for CountingWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.writes += 1;
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.flushes += 1;
        Ok(())
    }
}

/// A writer that accepts every write and fails every flush.
pub(crate) struct FailedFlush;

impl std::io::Write for FailedFlush {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Err(std::io::Error::other("disconnected"))
    }
}

/// Build a host projection containing a copied range from a member resource.
pub(crate) fn included_document(
    text: &str,
    member_path: &Path,
    member_bytes: &[u8],
    prepared: std::ops::Range<usize>,
    source_start: usize,
) -> crate::document::OutlineDocument {
    use crate::document::{
        origins::{Mapping, Origins, Run},
        prepared_text::Projection,
    };
    let member = std::sync::Arc::new(Snapshot {
        path: member_path.to_owned(),
        resource: crate::resource::ResourceData::new(member_bytes.to_vec(), None),
    });
    crate::document::OutlineDocument::from_projection(
        &crate::document::mode::ORG_MODE,
        Projection {
            anchors: Default::default(),
            appearance: Vec::new(),
            actions: Default::default(),
            text: std::borrow::Cow::Borrowed(text),
            literals: Literals::default(),
            source_spans: Vec::new(),
            origins: Some(
                Origins::new(
                    text,
                    vec![Run {
                        prepared,
                        source: member,
                        mapping: Mapping::Copied {
                            start: source_start,
                        },
                    }],
                )
                .unwrap(),
            ),
        },
    )
    .unwrap()
}

/// Create a FIFO fixture with the requested permissions.
#[cfg(unix)]
pub(crate) fn test_fifo(path: &std::path::Path, mode: u32) {
    rustix::fs::mkfifoat(
        rustix::fs::CWD,
        path,
        rustix::fs::Mode::from_bits_truncate(mode),
    )
    .unwrap();
}

/// Reap the fixture child even when an assertion aborts its parent test.
#[cfg(unix)]
pub(crate) struct TestChild(pub(crate) std::process::Child);
#[cfg(unix)]
impl Drop for TestChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[cfg(test)]
mod tests;

/// Runs `git -C directory args`, asserts it succeeded and returns its stdout.
pub(crate) fn git(directory: &Path, args: &[&str]) -> String {
    let output = crate::worker::git_command()
        .arg("-C")
        .arg(directory)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

/// Commits the index in `directory` as a fixed test author, unsigned, even
/// when it is empty.
pub(crate) fn git_commit(directory: &Path, message: &str) {
    git(
        directory,
        &[
            "-c",
            "commit.gpgsign=false",
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "--allow-empty",
            "-qm",
            message,
        ],
    );
}

// The directory tests exercise the same viewer-provided excerpt capability.
pub(crate) use crate::tui::capture_startup_environment;
pub(crate) use crate::tui::keymap::registry::{DerivedMode, registered_catalog};
pub(crate) fn excerpt_syntax(
    catalog: &pere_core::mode::Catalog,
) -> crate::directory::ExcerptSyntax<'_> {
    crate::directory::ExcerptSyntax {
        catalog,
        theme: crate::faces::settings().syntax_theme,
        highlighter: crate::tui::highlight_excerpt,
    }
}

/// A card with real bookkeeping drawers before its displayed title.
pub(crate) const REGION_CARD: &str = "* COMMENT meta\n:PROPERTIES:\n:CARD_ID:    C9001\n:TODO_STATE: STARTED\n:GROUPS:     C1154\n:DEPENDS_ON: C1155\n:END:\n:CLOCK:\nCLOCK: [2026-11-25 Wed 09:00]--[2026-11-25 Wed 09:10] => 0:10\n:END:\n:LOGBOOK:\n- State \"STARTED\" from \"TODO\" [2026-11-25 Wed 09:00]\n:END:\n#+title: C9001 — Region fixture\n\n* Context\nFirst paragraph.\n\n* Scope\nLater paragraph.\n";
