//! Temporary fixture directories, test PTYs and short socket directories.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

/// Physical temporary base for fixtures compared after canonicalization.
pub fn fixture_temp_root() -> PathBuf {
    std::env::temp_dir().canonicalize().unwrap()
}

/// A temporary directory holding fixture files at their repository-relative
/// paths, removed when dropped.
pub struct FixtureDir {
    root: PathBuf,
}

impl FixtureDir {
    pub fn new(files: &[(&str, &[u8])]) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = fixture_temp_root().join(format!(
            "pere-fixtures-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&root);
        for (path, contents) in files {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, contents).unwrap();
        }
        Self { root }
    }

    /// An empty fixture directory that already exists (`new` leaves the root
    /// absent until a file is written).
    pub fn existing() -> Self {
        let fixture = Self::new(&[]);
        std::fs::create_dir_all(&fixture.root).unwrap();
        fixture
    }

    pub fn path(&self) -> &Path {
        &self.root
    }

    /// Publish an executable through [`crate::executable::publish_executable`],
    /// which never holds a writer a sibling test's child could inherit.
    #[cfg(unix)]
    pub fn executable(&self, name: &str, bytes: &[u8]) {
        let path = self.root.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        crate::executable::publish_executable(&path, bytes);
    }

    /// Process-wide mutation: call only inside a run_isolated child.
    #[cfg(unix)]
    pub fn prepend_to_path(&self) {
        let mut paths = vec![self.path().to_owned()];
        paths.extend(std::env::split_paths(
            &std::env::var_os("PATH").unwrap_or_default(),
        ));
        // SAFETY: callers run inside a run_isolated child, which runs one
        // test, and call this before that test starts any thread that could
        // read the environment concurrently.
        unsafe { std::env::set_var("PATH", std::env::join_paths(paths).unwrap()) };
    }
}

impl Drop for FixtureDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// A short private directory for Unix socket paths, whose OS limit can be
/// smaller than a valid TMPDIR. Other fixture files stay under TMPDIR.
#[cfg(unix)]
pub fn socket_fixture() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("pere-s-")
        .tempdir_in("/tmp")
        .unwrap()
}

/// A private test PTY with uniquely owned master and slave descriptors.
#[cfg(unix)]
pub fn open_test_pty(size: Option<libc::winsize>) -> (std::fs::File, std::fs::File) {
    use std::os::fd::FromRawFd;
    let mut master = -1;
    let mut slave = -1;
    // SAFETY: descriptor slots and size are valid; null arguments request defaults.
    assert_eq!(
        unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null(),
                size.as_ref().map_or(std::ptr::null(), |size| size),
            )
        },
        0
    );
    // SAFETY: openpty returned fresh descriptors, each owned exactly once.
    unsafe {
        (
            std::fs::File::from_raw_fd(master),
            std::fs::File::from_raw_fd(slave),
        )
    }
}

/// Connect all child terminal streams to the owned slave.
#[cfg(unix)]
pub fn test_pty_stdio(command: &mut std::process::Command, slave: std::fs::File) {
    use std::process::Stdio;
    command
        .stdin(Stdio::from(slave.try_clone().unwrap()))
        .stdout(Stdio::from(slave.try_clone().unwrap()))
        .stderr(Stdio::from(slave));
}
