//! OS extension traits at the native and direct-WASIX platform boundary.
//!
//! These imports preserve byte paths and descriptor identity. The document,
//! window and command layers keep their existing platform-independent behavior.

#[cfg(unix)]
pub(crate) use std::os::unix::{ffi, net};

#[cfg(all(target_os = "wasi", target_vendor = "wasmer"))]
pub(crate) use std::os::wasi::{ffi, net};
