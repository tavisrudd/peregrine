//! Embeds every Rust source file under `src/` and `crates/*/src/` for tests that scan the
//! production source (such as the mode loader's guard), and a copy of every
//! Org file of the repository when retention requests a frozen corpus. Ordinary
//! corpus tests read their checkout at runtime; retained tests remain portable.
//! Only `test_fixtures` includes the generated lists, so release and debug
//! executables carry none of it.

use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

#[path = "src/org_corpus.rs"]
mod org_corpus;

/// Runs git in `root`; `None` when git is absent, this is no checkout or
/// the command fails (the Nix build has no `.git`).
fn git(root: &str, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(root)
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// Supplies the build identity that the `pere` binary passes to the library
/// (`PERE_BUILD_REV`, `PERE_BUILD_DIRTY`, `PERE_BUILD_PROFILE`; `src/main.rs`).
///
/// Dev and test builds (`PROFILE=debug`) get only the profile: they neither
/// watch `HEAD` nor embed a revision, so a commit with no source change does
/// not rerun this script, whose rerun would rebuild every target of the
/// package. The binary reports them as `dev`.
///
/// Release-based profiles keep the exact revision. A builder without a
/// checkout sets `PERE_BUILD_REV` (and `PERE_BUILD_DIRTY`) in the environment,
/// as flake.nix does, and the binary reads them from there. Else git supplies
/// them here, and `unknown` stands when neither can. Either way a new
/// revision reruns this script and so rebuilds the whole package in these
/// profiles, as before; only a separate binary package with its own build
/// script would avoid that.
fn build_identity(root: &str) {
    let profile = env::var("PROFILE").unwrap_or_else(|_| "unknown".into());
    println!("cargo:rustc-env=PERE_BUILD_PROFILE={profile}");
    if profile == "debug" {
        return;
    }
    println!("cargo:rerun-if-env-changed=PERE_BUILD_REV");
    if env::var("PERE_BUILD_REV").is_ok_and(|rev| !rev.is_empty()) {
        return;
    }
    for name in ["HEAD", "logs/HEAD"] {
        if let Some(path) = git(root, &["rev-parse", "--git-path", name]) {
            println!(
                "cargo:rerun-if-changed={}",
                Path::new(root).join(path).display()
            );
        }
    }
    let rev = git(root, &["rev-parse", "--short=12", "HEAD"]).unwrap_or_else(|| "unknown".into());
    let dirty = git(root, &["status", "--porcelain", "--untracked-files=no"])
        .is_some_and(|status| !status.is_empty());
    println!("cargo:rustc-env=PERE_BUILD_REV={rev}");
    println!("cargo:rustc-env=PERE_BUILD_DIRTY={}", u8::from(dirty));
}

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

/// Copies the repository's Org files into `OUT_DIR` and lists them. The
/// retainer opts into a frozen snapshot; ordinary test binaries read live files
/// so a notes edit does not need a build-script refresh or recompilation.
fn org_corpus(root: &Path, out_dir: &Path) {
    println!("cargo:rerun-if-env-changed=PERE_EMBED_TEST_CORPUS");
    if !env::var("PERE_EMBED_TEST_CORPUS").is_ok_and(|value| value == "1") {
        fs::write(out_dir.join("org_corpus.rs"), "None").expect("write live corpus selection");
        return;
    }
    let found = org_corpus::files(root);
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
    // Guarded builds identify the invoking manifest so a shared target cannot
    // retain fixture lists generated for another checkout.
    println!("cargo:rerun-if-env-changed=PERE_CARGO_FIXTURE_ROOT");
    // A directory makes cargo rerun this script when any file below it
    // changes, is added or is removed.
    println!("cargo:rerun-if-changed=src");
    println!("cargo:rerun-if-changed=crates");
    println!("cargo:rerun-if-changed=build.rs");
    let root = env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR");
    build_identity(&root);
    let mut found = Vec::new();
    let root_path = Path::new(&root);
    sources(&root_path.join("src"), &mut found);
    for entry in fs::read_dir(root_path.join("crates")).expect("read workspace crates") {
        let source_dir = entry.expect("workspace crate entry").path().join("src");
        if source_dir.is_dir() {
            sources(&source_dir, &mut found);
        }
    }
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
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    fs::write(out_dir.join("sources.rs"), list).expect("write sources.rs");
    org_corpus(Path::new(&root), &out_dir);
}
