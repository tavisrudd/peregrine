//! OS extension traits at the native and direct-WASIX platform boundary.
//!
//! These imports preserve byte paths and descriptor identity. The document,
//! window and command layers keep their existing platform-independent behavior.

#[cfg(unix)]
pub(crate) use std::os::unix::{ffi, net};

#[cfg(all(target_os = "wasi", target_vendor = "wasmer"))]
pub(crate) use std::os::wasi::{ffi, net};

/// Backend promise about terminal cells across a focus change.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum FocusPreservation {
    #[default]
    Unknown,
    Preserved,
}

/// Resolve the browser adapter's declaration at startup. Native terminals do
/// not offer this contract, even if their environment contains the token.
pub(crate) fn focus_preservation(value: Option<&std::ffi::OsStr>) -> FocusPreservation {
    if cfg!(all(target_os = "wasi", target_vendor = "wasmer"))
        && value == Some(std::ffi::OsStr::new("in-page"))
    {
        FocusPreservation::Preserved
    } else {
        FocusPreservation::Unknown
    }
}
