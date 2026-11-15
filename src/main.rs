//! The `pere` executable: passes its build identity and its mode catalog to
//! the application library, whose code never reads the identity at compile
//! time and never lists the mode packages.
//!
//! `build.rs` sets `PERE_BUILD_PROFILE`, and `PERE_BUILD_REV` and
//! `PERE_BUILD_DIRTY` from Git for release-based profiles; a builder without
//! a checkout (the Nix package) sets the latter two in the environment
//! instead. Dev and test builds report `dev` whatever those hold
//! ([`peregrine::BuildIdentity::from_build`]).

use peregrine::mode::{BASE, Catalog, DIRECTORY, LANG, ModePackage, ORG, VIEWER};

/// The application's mode packages in load order, like the package list of
/// an Emacs init file (see `src/application_packages.rs`).
static PACKAGES: &[&ModePackage] = include!("application_packages.rs");

// Every role the catalog's callers ask for is claimed, checked when the binary
// is built: a list that drops a claim fails the build, not the first launch.
const _: () = assert!(
    Catalog::claims_every_role(PACKAGES),
    "a role no application package claims"
);

fn main() {
    peregrine::run(
        peregrine::BuildIdentity::from_build(
            env!("PERE_BUILD_PROFILE"),
            option_env!("PERE_BUILD_REV"),
            option_env!("PERE_BUILD_DIRTY"),
        ),
        Catalog::new(PACKAGES),
    );
}
