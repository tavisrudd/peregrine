//! The `pere` executable: passes its build identity to the application
//! library, whose code never reads it at compile time.
//!
//! `build.rs` sets `PERE_BUILD_REV` and `PERE_BUILD_DIRTY` from Git for
//! release-based profiles; a builder without a checkout (the Nix package)
//! sets them in the environment instead. Dev and test builds set neither and
//! report `dev`.

fn main() {
    peregrine::run(peregrine::BuildIdentity {
        rev: option_env!("PERE_BUILD_REV").unwrap_or(peregrine::BuildIdentity::DEV.rev),
        dirty: matches!(option_env!("PERE_BUILD_DIRTY"), Some("1")),
        profile: env!("PERE_BUILD_PROFILE"),
    });
}
