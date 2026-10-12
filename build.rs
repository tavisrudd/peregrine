//! Embeds every Rust source file under `src/` and `crates/*/src/` for tests that scan the
//! production source (such as the mode loader's guard), and a copy of every
//! Org file of the repository for the render parity test, so they pass from
//! a test executable run away from its checkout, as a retained control is.
//! Only `test_fixtures` includes the generated lists, so release and debug
//! executables carry none of it.

use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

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

/// Embeds the build identity the on-disk log records (`OV_BUILD_REV`,
/// `OV_BUILD_DIRTY`, `OV_BUILD_PROFILE`). A builder without a checkout sets
/// `OV_BUILD_REV` (and `OV_BUILD_DIRTY`) itself, as flake.nix does; else git
/// supplies them, and `unknown` stands when neither can.
fn build_identity(root: &str) {
    println!("cargo:rerun-if-env-changed=OV_BUILD_REV");
    println!("cargo:rerun-if-env-changed=OV_BUILD_DIRTY");
    for name in ["HEAD", "logs/HEAD"] {
        if let Some(path) = git(root, &["rev-parse", "--git-path", name]) {
            println!(
                "cargo:rerun-if-changed={}",
                Path::new(root).join(path).display()
            );
        }
    }
    let given = env::var("OV_BUILD_REV").ok().filter(|rev| !rev.is_empty());
    let (rev, dirty) = match given {
        Some(rev) => (rev, env::var("OV_BUILD_DIRTY").is_ok_and(|d| d == "1")),
        None => (
            git(root, &["rev-parse", "--short=12", "HEAD"]).unwrap_or_else(|| "unknown".into()),
            git(root, &["status", "--porcelain", "--untracked-files=no"])
                .is_some_and(|status| !status.is_empty()),
        ),
    };
    println!("cargo:rustc-env=OV_BUILD_REV={rev}");
    println!("cargo:rustc-env=OV_BUILD_DIRTY={}", u8::from(dirty));
    let profile = env::var("PROFILE").unwrap_or_else(|_| "unknown".into());
    println!("cargo:rustc-env=OV_BUILD_PROFILE={profile}");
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

/// Every `.org` file below `directory`, skipping hidden directories (the
/// agents' worktrees among them) and build output.
fn org_files(directory: &Path, found: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if path.is_dir() {
            if !name.starts_with('.') && name != "target" {
                org_files(&path, found);
            }
        } else if path.extension().is_some_and(|extension| extension == "org") {
            found.push(path);
        }
    }
}

/// Copies the repository's Org files into `OUT_DIR` and lists them. The
/// copies are taken whenever this script runs (a change under `src/` or
/// `crates/`), not on every edit of a note, which would rebuild the crate each time.
fn org_corpus(root: &Path, out_dir: &Path) {
    let mut found = Vec::new();
    org_files(root, &mut found);
    found.sort();
    let copies = out_dir.join("org-corpus");
    let _ = fs::remove_dir_all(&copies);
    fs::create_dir_all(&copies).expect("create org-corpus");
    let mut list = String::from("&[\n");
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
    list.push(']');
    fs::write(out_dir.join("org_corpus.rs"), list).expect("write org_corpus.rs");
}

fn main() {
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
