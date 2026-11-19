//! The `pere` executable: passes its build identity and its mode catalog to
//! the application library, whose code never reads the identity at compile
//! time and never lists the mode packages.
//!
//! `build.rs` sets `PERE_BUILD_PROFILE`, and `PERE_BUILD_REV` and
//! `PERE_BUILD_DIRTY` from Git for release-based profiles; a builder without
//! a checkout (the Nix package) sets the latter two in the environment
//! instead. Dev and test builds report `dev` whatever those hold
//! ([`peregrine::BuildIdentity::from_build`]). The Nix package sets
//! neither, so its binary does not change with each commit; it installs the
//! commit in a file that the library reads when a report first names the
//! revision ([`peregrine::BuildIdentity::noting_installed`]).

use pere_core::mode::{Catalog, ModePackage};
use peregrine::mode::packages;

/// The application's mode packages in load order, like the package list of
/// an Emacs init file (see `application_packages.rs`).
static PACKAGES: &[&ModePackage] = include!("application_packages.rs");

// Catalog construction checks every role at compile time.
static CATALOG: Catalog = Catalog::new(PACKAGES);

fn main() {
    peregrine::run(
        peregrine::BuildIdentity::from_build(
            env!("PERE_BUILD_PROFILE"),
            option_env!("PERE_BUILD_REV"),
            option_env!("PERE_BUILD_DIRTY"),
        )
        .noting_installed(
            std::env::current_exe()
                .ok()
                .and_then(|exe| exe.parent().map(std::path::Path::to_path_buf)),
        ),
        CATALOG.clone(),
    );
}
