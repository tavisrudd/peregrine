//! Optionally embeds the Org test corpus.
//! Ordinary corpus tests read the checkout; retained tests use a snapshot.

use std::{
    env, fs,
    path::{Path, PathBuf},
};

#[path = "src/org_corpus.rs"]
mod org_corpus;

/// Copies the repository's Org files into `OUT_DIR` and lists them. The
/// retainer opts into a frozen snapshot; ordinary test binaries read live files
/// so a notes edit does not need a build-script refresh or recompilation.
fn org_corpus(root: &Path, out_dir: &Path) {
    println!("cargo:rerun-if-env-changed=PERE_EMBED_TEST_CORPUS");
    if !env::var("PERE_EMBED_TEST_CORPUS").is_ok_and(|value| value == "1") {
        fs::write(out_dir.join("org_corpus.rs"), "None").expect("write live corpus selection");
        return;
    }
    println!("cargo:rustc-cfg=pere_embed_test_corpus");
    let (found, directories) = org_corpus::inventory(root);
    // Watching the root recursively would include the linked target directory.
    for path in directories
        .iter()
        .filter(|path| path.as_path() != root)
        .chain(&found)
    {
        println!("cargo:rerun-if-changed={}", path.display());
    }
    let copies = out_dir.join("org-corpus");
    let _ = fs::remove_dir_all(&copies);
    fs::create_dir_all(&copies).expect("create org-corpus");
    let mut list = String::from("Some(&[\n");
    for (index, path) in found.iter().enumerate() {
        let copy = copies.join(format!("{index}.org"));
        fs::copy(path, &copy).expect("copy an Org file");
        let relative = path.strip_prefix(root).expect("Org file under the root");
        list.push_str(&format!(
            "    ({:?}, include_bytes!({:?})),\n",
            relative.to_str().expect("UTF-8 Org path"),
            copy.to_str().expect("UTF-8 OUT_DIR")
        ));
    }
    list.push_str("])");
    fs::write(out_dir.join("org_corpus.rs"), list).expect("write org_corpus.rs");
}

fn main() {
    println!("cargo:rustc-check-cfg=cfg(pere_embed_test_corpus)");
    // Guarded builds identify the invoking manifest so a shared target cannot
    // retain a corpus snapshot generated for another checkout.
    println!("cargo:rerun-if-env-changed=PERE_CARGO_FIXTURE_ROOT");
    println!("cargo:rerun-if-changed=build.rs");
    let root = env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR");
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    org_corpus(Path::new(&root), &out_dir);
}
