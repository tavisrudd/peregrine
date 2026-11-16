//! The workspace crates' layer order: a crate depends only on crates in
//! lower layers, so the graph stays acyclic and an edit to an upper crate
//! never rebuilds a lower one. `pere-core` is the lowest crate above the
//! leaves; `pere-runtime` depends on it for command names.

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
    &["pere-ext"],
    &["peregrine"],
    &["pere-bin"],
];

fn layer(package: &str) -> Option<usize> {
    LAYERS.iter().position(|layer| layer.contains(&package))
}

/// One message per manifest that is missing from [`LAYERS`] and per
/// dependency on a workspace package in the same or a higher layer.
fn layer_problems(manifests: &[(&str, &str)]) -> Vec<String> {
    const TABLES: [&str; 3] = ["dependencies", "dev-dependencies", "build-dependencies"];
    let mut problems = Vec::new();
    for (manifest, text) in manifests {
        let parsed: toml::Table = text
            .parse()
            .unwrap_or_else(|error| panic!("{manifest}: {error}"));
        let Some(name) = parsed
            .get("package")
            .and_then(|package| package.get("name"))
            .and_then(toml::Value::as_str)
        else {
            continue;
        };
        let Some(own) = layer(name) else {
            problems.push(format!("{manifest}: {name} has no layer in LAYERS"));
            continue;
        };
        let mut tables: Vec<&toml::Value> =
            TABLES.iter().filter_map(|kind| parsed.get(*kind)).collect();
        if let Some(targets) = parsed.get("target").and_then(toml::Value::as_table) {
            for target in targets.values() {
                tables.extend(TABLES.iter().filter_map(|kind| target.get(*kind)));
            }
        }
        for table in tables.iter().filter_map(|table| table.as_table()) {
            for (key, spec) in table {
                let package = spec
                    .get("package")
                    .and_then(toml::Value::as_str)
                    .unwrap_or(key);
                if let Some(other) = layer(package)
                    && other >= own
                {
                    problems.push(format!(
                        "{manifest}: {name} depends on {package}, which is not in a lower layer"
                    ));
                }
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
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut manifests = vec![(
        "Cargo.toml".to_owned(),
        std::fs::read_to_string(root.join("Cargo.toml")).unwrap(),
    )];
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
            .any(|(path, _)| path == "crates/pere-core/Cargo.toml"),
        "{manifests:?}"
    );
    let manifests: Vec<_> = manifests
        .iter()
        .map(|(path, text)| (path.as_str(), text.as_str()))
        .collect();
    let problems = layer_problems(&manifests);
    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
}

#[test]
fn an_edge_to_an_equal_or_higher_layer_fails() {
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
        assert_eq!(layer_problems(&[("m", &text)]).len(), 1, "{text}");
    }
    let renamed = "[package]\nname = \"pere-core\"\n\
                   [target.'cfg(unix)'.dependencies]\nrt = { package = \"pere-runtime\", path = \"../r\" }\n";
    assert_eq!(layer_problems(&[("m", renamed)]).len(), 1);
    let unknown = "[package]\nname = \"pere-new\"\n";
    assert_eq!(layer_problems(&[("m", unknown)]).len(), 1);
    for (name, dependency) in [
        ("pere-runtime", "pere-core"),
        ("pere-core", "pere-render"),
        ("peregrine", "pere-runtime"),
    ] {
        let text = manifest(name, "dependencies", dependency);
        assert!(layer_problems(&[("m", &text)]).is_empty(), "{text}");
    }
}
