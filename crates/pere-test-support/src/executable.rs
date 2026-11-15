//! Executable test fixtures published without an inheritable writer.
//!
//! Executing a file fails with ETXTBSY while any open file description
//! still writes it. A test that writes a stub executable in its own process
//! holds such a writer, and a child that a sibling test thread forks in that
//! window inherits it until the child execs or exits, even through
//! `O_CLOEXEC`; closing the test's own handle does not end it. So the writer
//! is opened only in a short-lived shell child whose exit the test awaits: no
//! thread of the test process ever holds it. The finished file is then
//! renamed into place, which replaces rather than rewrites a previous
//! publication, so writers inherited from that one do not reach the new file.
//!
//! The application's unit tests reach this through its `test_fixtures`;
//! integration tests through `tests/common`. It depends only on `std`.

use std::ffi::OsStr;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

/// Publish `bytes` at `path` as an executable (mode 0755). The parent
/// directory must exist; a file already at `path` is replaced.
pub fn publish_executable(path: &Path, bytes: &[u8]) {
    publish(path, "cat > \"$1\"", None, Some(bytes));
}

/// Publish a copy of the file at `source` at `path` as an executable
/// (mode 0755), as [`publish_executable`] does.
pub fn copy_executable(path: &Path, source: &Path) {
    publish(path, "cat \"$2\" > \"$1\"", Some(source.as_os_str()), None);
}

fn publish(path: &Path, script: &str, source: Option<&OsStr>, input: Option<&[u8]>) {
    use std::os::unix::fs::PermissionsExt;
    let staging = staging_path(path);
    let mut command = Command::new("/bin/sh");
    command
        .args(["-c", script, "pere-fixture"])
        .arg(&staging)
        .args(source)
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        });
    let mut child = command.spawn().unwrap();
    if let Some(bytes) = input {
        // The pipe is the only writer this process holds; dropping it ends
        // the child's input.
        child.stdin.take().unwrap().write_all(bytes).unwrap();
    }
    let status = child.wait().unwrap();
    assert!(
        status.success(),
        "staging {} failed: {status}",
        path.display()
    );
    std::fs::set_permissions(&staging, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::rename(&staging, path).unwrap();
}

/// A sibling of `path` unique to this publication, so concurrent publications
/// in one directory never share a staging file.
fn staging_path(path: &Path) -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let name = path.file_name().unwrap().to_string_lossy();
    path.with_file_name(format!(
        ".{name}.{}-{}.pending",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ))
}

/// A child process that keeps a writer to a file alive after the test closes
/// its own handle: the fork-to-exec window of a sibling test's child,
/// stretched until [`InheritedWriter::release`] or drop.
pub struct InheritedWriter(Child);

impl InheritedWriter {
    /// Open `path` for writing, hand the writer to a waiting child as its
    /// stderr, close this process's handle, and return once the child runs.
    pub fn hold(path: &Path) -> Self {
        let writer = std::fs::OpenOptions::new().write(true).open(path).unwrap();
        let mut holder = Self(
            Command::new("/bin/sh")
                .args(["-c", "printf 'ready\\n'; read -r release"])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::from(writer))
                .spawn()
                .unwrap(),
        );
        let mut ready = String::new();
        BufReader::new(holder.0.stdout.take().unwrap())
            .read_line(&mut ready)
            .unwrap();
        assert_eq!(ready, "ready\n");
        holder
    }

    /// Let the child exit and check that it held the writer to the end.
    pub fn release(mut self) {
        writeln!(self.0.stdin.take().unwrap(), "release").unwrap();
        assert!(self.0.wait().unwrap().success());
    }
}

impl Drop for InheritedWriter {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[cfg(test)]
mod tests;
