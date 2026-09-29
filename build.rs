//! Embeds every Rust source file under `src/` for the tests that scan the
//! production source (such as the mode loader's guard), so they pass from a
//! test executable run away from its checkout, as a retained control is.
//! Only `test_fixtures::SOURCES` includes the generated list, so release and
//! debug executables carry none of it.

use std::{env, fs, path::Path};

fn sources(directory: &Path, found: &mut Vec<String>) {
    for entry in fs::read_dir(directory).expect("read src") {
        let path = entry.expect("src entry").path();
        if path.is_dir() {
            sources(&path, found);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            found.push(path.to_str().expect("UTF-8 source path").to_owned());
        }
    }
}

fn main() {
    // A directory makes cargo rerun this script when any file below it
    // changes, is added or is removed.
    println!("cargo:rerun-if-changed=src");
    println!("cargo:rerun-if-changed=build.rs");
    let root = env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR");
    let mut found = Vec::new();
    sources(&Path::new(&root).join("src"), &mut found);
    found.sort();
    let mut list = String::from("&[\n");
    for path in &found {
        let relative = Path::new(path)
            .strip_prefix(&root)
            .expect("source under the manifest directory");
        list.push_str(&format!(
            "    ({:?}, include_str!({:?})),\n",
            relative.to_str().expect("UTF-8 source path"),
            path
        ));
    }
    list.push(']');
    let out = Path::new(&env::var("OUT_DIR").expect("OUT_DIR")).join("sources.rs");
    fs::write(out, list).expect("write sources.rs");
}
