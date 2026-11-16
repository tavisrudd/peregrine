//! Embeds the executable's build identity.
use std::{env, path::Path, process::Command};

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
    if let Some(checkout) = git(root, &["rev-parse", "--show-toplevel"]) {
        for path in ["src", "crates", "Cargo.toml"] {
            println!(
                "cargo:rerun-if-changed={}",
                Path::new(&checkout).join(path).display()
            );
        }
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

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let root = env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR");
    build_identity(&root);
}
