//! Supplies build identity and optionally embeds the Org test corpus.
//! Ordinary corpus tests read the checkout; retained tests use a snapshot.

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
    build_identity(&root);
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    org_corpus(Path::new(&root), &out_dir);
}
