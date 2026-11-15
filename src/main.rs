//! The `pere` executable: passes its build identity to the application
//! library, whose code never reads it at compile time.
//!
//! `build.rs` sets `PERE_BUILD_PROFILE`, and `PERE_BUILD_REV` and
//! `PERE_BUILD_DIRTY` from Git for release-based profiles; a builder without
//! a checkout (the Nix package) sets the latter two in the environment
//! instead. Dev and test builds report `dev` whatever those hold
//! ([`peregrine::BuildIdentity::from_build`]).

fn main() {
    peregrine::run(peregrine::BuildIdentity::from_build(
        env!("PERE_BUILD_PROFILE"),
        option_env!("PERE_BUILD_REV"),
        option_env!("PERE_BUILD_DIRTY"),
    ));
}
