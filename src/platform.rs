//! OS extension traits at the native and direct-WASIX platform boundary.
//!
//! These imports preserve byte paths and descriptor identity. The document,
//! window and command layers keep their existing platform-independent behavior.

#[cfg(any(unix, all(target_os = "wasi", target_vendor = "wasmer")))]
pub(crate) mod poll;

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

/// Ring a nonblocking socket; a full socket already carries a notification.
/// Rust 1.99 sends one byte with one async-signal-safe `send`, and constructs
/// OS errors without allocation. Call only with a prepared, retained socket.
#[cfg(unix)]
pub(crate) fn notify_socket(writer: &net::UnixStream) {
    notify_write(writer);
}

#[cfg(unix)]
fn notify_write(mut writer: impl std::io::Write) {
    loop {
        match writer.write(&[1]) {
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            _ => return,
        }
    }
}

/// Keep a closed peer from delivering SIGPIPE on platforms without MSG_NOSIGNAL.
#[cfg(unix)]
pub(crate) fn prepare_notification_socket(writer: &net::UnixStream) -> std::io::Result<()> {
    #[cfg(target_vendor = "apple")]
    {
        use std::os::fd::AsRawFd;
        let enabled: libc::c_int = 1;
        // SAFETY: the socket is live and the option points to an initialized integer.
        let result = unsafe {
            libc::setsockopt(
                writer.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_NOSIGPIPE,
                (&enabled as *const libc::c_int).cast(),
                std::mem::size_of_val(&enabled) as libc::socklen_t,
            )
        };
        if result != 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    #[cfg(not(target_vendor = "apple"))]
    let _ = writer;
    Ok(())
}

#[cfg(test)]
mod tests;
