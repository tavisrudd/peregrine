//! Immutable resource loading envelope shared by interactive and headless
//! consumers. Mode selection consumes supplied metadata only at this boundary.
use crate::{
    mode::{self, LoadedText, MajorMode},
    resource::ResourceData,
    worker::WorkerPermit,
};
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
};

/// Capture ordinary disk text and the generation that supplied it. The
/// opened descriptor, its final state and the path must all name one file
/// generation before bytes can be published.
pub(crate) fn read_file_snapshot(
    path: &Path,
    permit: &WorkerPermit,
) -> io::Result<Arc<ResourceData>> {
    read_file_snapshot_after(path, permit, read_raw_checked, || {})
}

/// Capture one coherent regular-file generation without retaining more than
/// `max_bytes`. The limit is checked during reading, including growing files.
pub(crate) fn read_file_snapshot_bounded(
    path: &Path,
    permit: &WorkerPermit,
    max_bytes: usize,
) -> io::Result<Arc<ResourceData>> {
    read_file_snapshot_after(
        path,
        permit,
        |file, permit| read_raw_checked_bounded(file, permit, Some(max_bytes)),
        || {},
    )
}

/// A bounded metadata prefix, not authority for a complete resource snapshot.
/// A matching cached stamp skips the read. All file operations stay on the
/// caller's worker; held hovers intentionally retain their accepted result.
pub(crate) struct FilePrefix {
    pub stamp: crate::resource::FileStamp,
    pub bytes: Option<Vec<u8>>,
}

pub(crate) fn read_file_prefix(
    path: &Path,
    permit: &WorkerPermit,
    max_bytes: usize,
    max_lines: usize,
    cached: Option<&crate::resource::FileStamp>,
) -> io::Result<FilePrefix> {
    use io::Read;
    permit.check().map_err(io::Error::other)?;
    let mut file = open_candidate(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(io::Error::other("not a regular file"));
    }
    let stamp = crate::resource::FileStamp::from_metadata(&metadata);
    if cached == Some(&stamp) {
        return Ok(FilePrefix { stamp, bytes: None });
    }
    let mut bytes = Vec::with_capacity(max_bytes.min(4096));
    let mut chunk = [0; 4096];
    let mut lines = 0;
    while bytes.len() < max_bytes && lines < max_lines {
        permit.check().map_err(io::Error::other)?;
        let limit = chunk.len().min(max_bytes - bytes.len());
        let count = file.read(&mut chunk[..limit])?;
        if count == 0 {
            break;
        }
        let mut end = count;
        for (index, byte) in chunk[..count].iter().enumerate() {
            if *byte == b'\n' {
                lines += 1;
                if lines == max_lines {
                    end = index + 1;
                    break;
                }
            }
        }
        bytes.extend_from_slice(&chunk[..end]);
    }
    permit.check().map_err(io::Error::other)?;
    Ok(FilePrefix {
        stamp,
        bytes: Some(bytes),
    })
}

fn read_text_file_snapshot_after(
    path: &Path,
    permit: &WorkerPermit,
    after_read: impl FnOnce(),
) -> io::Result<Arc<ResourceData>> {
    read_file_snapshot_after(
        path,
        permit,
        |file, permit| {
            crate::input_safety::read_text_checked(file, || {
                permit.check().map_err(io::Error::other)
            })
        },
        after_read,
    )
}

fn read_file_snapshot_after(
    path: &Path,
    permit: &WorkerPermit,
    read: impl FnOnce(&mut fs::File, &WorkerPermit) -> io::Result<Vec<u8>>,
    after_read: impl FnOnce(),
) -> io::Result<Arc<ResourceData>> {
    read_file_snapshot_with_origin(path, permit, read, after_read, |file, permit| {
        read_origin(file, Some(permit))
    })
}

fn read_file_snapshot_with_origin(
    path: &Path,
    permit: &WorkerPermit,
    read: impl FnOnce(&mut fs::File, &WorkerPermit) -> io::Result<Vec<u8>>,
    after_read: impl FnOnce(),
    origin: impl FnOnce(
        &fs::File,
        &WorkerPermit,
    ) -> io::Result<Option<Arc<crate::resource::OriginDescriptor>>>,
) -> io::Result<Arc<ResourceData>> {
    permit.check().map_err(io::Error::other)?;
    let mut file = open_candidate(path)?;
    let before = file.metadata()?;
    if !before.is_file() {
        let message = if before.is_dir() {
            format!("target is a directory: {}", path.display())
        } else {
            "not a regular file".to_owned()
        };
        return Err(io::Error::new(io::ErrorKind::InvalidInput, message));
    }
    let bytes = read(&mut file, permit)?;
    after_read();
    let origin = origin(&file, permit)?;
    let backing = if origin.is_some() {
        fs::canonicalize(path)?
    } else {
        path.to_owned()
    };
    let after = file.metadata()?;
    let current = fs::metadata(path)?;
    permit.check().map_err(io::Error::other)?;
    let stamp = crate::resource::FileStamp::from_metadata(&after);
    if stamp != crate::resource::FileStamp::from_metadata(&before)
        || stamp != crate::resource::FileStamp::from_metadata(&current)
    {
        return Err(io::Error::other(
            "File changed while loading; try C-l again",
        ));
    }
    let mut resource = ResourceData::from_file_snapshot(bytes, &backing, stamp);
    Arc::get_mut(&mut resource)
        .expect("private snapshot")
        .origin = origin;
    Ok(resource)
}

#[cfg(unix)]
fn open_candidate(path: &Path) -> io::Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
}

#[cfg(not(unix))]
fn open_candidate(path: &Path) -> io::Result<fs::File> {
    fs::File::open(path)
}

fn read_raw_checked(file: &mut fs::File, permit: &WorkerPermit) -> io::Result<Vec<u8>> {
    read_raw_checked_bounded(file, permit, None)
}

/// Read bytes from an already validated descriptor without imposing pathname authority.
pub(crate) fn read_raw_checked_bounded(
    file: &mut fs::File,
    permit: &WorkerPermit,
    maximum: Option<usize>,
) -> io::Result<Vec<u8>> {
    use io::Read;
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 64 * 1024];
    loop {
        permit.check().map_err(io::Error::other)?;
        let read_limit = maximum.map_or(chunk.len(), |maximum| {
            maximum
                .saturating_sub(bytes.len())
                .saturating_add(1)
                .min(chunk.len())
        });
        let count = file.read(&mut chunk[..read_limit])?;
        if count == 0 {
            return Ok(bytes);
        }
        if maximum.is_some_and(|maximum| count > maximum.saturating_sub(bytes.len())) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "File exceeds snapshot byte limit",
            ));
        }
        if let Some(maximum) = maximum {
            if bytes.capacity() - bytes.len() < count {
                let needed = bytes.len() + count;
                let capacity = needed.max(bytes.capacity().saturating_mul(2)).min(maximum);
                bytes.reserve_exact(capacity - bytes.len());
            }
        }
        bytes.extend_from_slice(&chunk[..count]);
    }
}

pub(crate) struct Envelope {
    pub resource: Arc<ResourceData>,
    pub mode: &'static MajorMode,
    pub path: PathBuf,
    pub styled: Option<Vec<String>>,
}
pub(crate) fn load(
    path: &Path,
    pin: Option<&str>,
    preferred: Option<&'static MajorMode>,
    width: usize,
    permit: Option<&WorkerPermit>,
    raw: impl FnOnce(&Path, Option<&str>, &'static MajorMode, usize) -> io::Result<LoadedText>,
) -> io::Result<Envelope> {
    load_after_snapshot(path, pin, preferred, width, permit, || {}, raw)
}

pub(crate) fn load_after_snapshot(
    path: &Path,
    pin: Option<&str>,
    preferred: Option<&'static MajorMode>,
    width: usize,
    permit: Option<&WorkerPermit>,
    after_read: impl FnOnce(),
    raw: impl FnOnce(&Path, Option<&str>, &'static MajorMode, usize) -> io::Result<LoadedText>,
) -> io::Result<Envelope> {
    let mode = preferred.unwrap_or_else(|| mode::mode_for(path));
    let disk_snapshot = !crate::frontend::is_virtual(path)
        && pin.is_none()
        && !mode.is_special()
        && !crate::paths::is_stdin_buffer(path);
    let (mut resource, styled) = if crate::frontend::is_virtual(path) {
        let permit =
            permit.ok_or_else(|| io::Error::other("resource loading requires a worker"))?;
        (
            crate::frontend::read(permit, path, pin, false).expect("registered resource")?,
            None,
        )
    } else if disk_snapshot {
        let permit =
            permit.ok_or_else(|| io::Error::other("resource loading requires a worker"))?;
        let resource =
            read_text_file_snapshot_after(path, permit, after_read).map_err(|error| {
                let message = error.to_string();
                let message = if message.starts_with("target is a directory: ") {
                    message
                } else {
                    format!("{}: {message}", path.display())
                };
                io::Error::new(error.kind(), message)
            })?;
        (resource, None)
    } else {
        let _ = after_read;
        let loaded = raw(path, pin, mode, width)?;
        (
            ResourceData::from_file(loaded.plain, pin.map(str::to_owned), path),
            loaded.styled,
        )
    };
    if resource.authority.is_none() && !disk_snapshot && !crate::paths::is_stdin_buffer(path) {
        attach_origin(&mut resource, path, permit)?;
    }
    let presented = if resource.origin.is_some() && resource.authority.is_none() {
        let canonical = if disk_snapshot {
            resource
                .backing_path
                .clone()
                .expect("disk snapshot backing")
        } else {
            fs::canonicalize(path)?
        };
        Arc::get_mut(&mut resource)
            .ok_or_else(|| {
                io::Error::other("mounted namespace admission requires a private snapshot")
            })?
            .backing_path = Some(canonical.clone());
        canonical
    } else {
        path.to_owned()
    };
    let path = resource
        .authority
        .as_ref()
        .map_or_else(|| presented, |authority| authority.path().to_owned());
    let mode = preferred.map_or_else(|| mode::mode_for_resource(&path, &resource), Ok)?;
    Ok(Envelope {
        resource,
        mode,
        path,
        styled,
    })
}

/// Non-disk envelopes keep their existing optional mounted-origin policy.
/// Ordinary disk snapshots read the origin inside the descriptor transaction.
pub(crate) fn attach_origin(
    resource: &mut Arc<ResourceData>,
    path: &Path,
    permit: Option<&WorkerPermit>,
) -> io::Result<()> {
    #[cfg(not(target_os = "linux"))]
    let _ = (resource, path, permit);
    #[cfg(target_os = "linux")]
    if permit.is_some() {
        let file = match open_candidate(path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
        };
        Arc::get_mut(resource)
            .ok_or_else(|| io::Error::other("origin admission requires a private snapshot"))?
            .origin = read_origin(&file, permit)?;
    }
    Ok(())
}

fn read_origin(
    file: &fs::File,
    permit: Option<&WorkerPermit>,
) -> io::Result<Option<Arc<crate::resource::OriginDescriptor>>> {
    #[cfg(not(target_os = "linux"))]
    let _ = (file, permit);
    #[cfg(target_os = "linux")]
    if let Some(permit) = permit {
        use std::os::fd::AsRawFd;
        permit.check().map_err(io::Error::other)?;
        let mut bytes = [0u8; 32768];
        // SAFETY: the descriptor and writable fixed-size buffer outlive this call.
        let count = unsafe {
            libc::fgetxattr(
                file.as_raw_fd(),
                c"user.ov.origin".as_ptr(),
                bytes.as_mut_ptr().cast(),
                bytes.len(),
            )
        };
        if count < 0 {
            let error = io::Error::last_os_error();
            if matches!(
                error.raw_os_error(),
                Some(libc::ENODATA | libc::EOPNOTSUPP | libc::ENOENT)
            ) {
                return Ok(None);
            }
            return Err(error);
        }
        permit.check().map_err(io::Error::other)?;
        let value = serde_json::from_slice(&bytes[..count as usize]).map_err(io::Error::other)?;
        return crate::resource::OriginDescriptor::decode(&value)
            .map(|origin| Some(Arc::new(origin)));
    }
    Ok(None)
}

#[cfg(target_os = "linux")]
#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::FileTimes;
    use std::os::unix::{ffi::OsStrExt, fs::symlink};

    fn set_origin(file: &fs::File, physical: &str) {
        use std::os::fd::AsRawFd;
        let bytes =
            serde_json::to_vec(&serde_json::json!({"path":physical,"cwd":"/origin"})).unwrap();
        // SAFETY: the open descriptor and immutable JSON buffer outlive the call.
        assert_eq!(
            unsafe {
                libc::fsetxattr(
                    file.as_raw_fd(),
                    c"user.ov.origin".as_ptr(),
                    bytes.as_ptr().cast(),
                    bytes.len(),
                    0,
                )
            },
            0
        );
    }

    #[test]
    fn origin_and_bytes_share_the_descriptor_and_final_validation() {
        let fixture = crate::test_fixtures::FixtureDir::new(&[
            ("file.org", b"* Before\n"),
            ("next.org", b"* After!\n"),
        ]);
        let path = fixture.path().join("file.org");
        let replacement = fixture.path().join("next.org");
        let original = fs::File::open(&path).unwrap();
        set_origin(&original, "/origin/before.org");
        let next = fs::File::open(&replacement).unwrap();
        set_origin(&next, "/origin/after.org");
        let modified = original.metadata().unwrap().modified().unwrap();
        next.set_times(FileTimes::new().set_modified(modified))
            .unwrap();
        let result = read_file_snapshot_with_origin(
            &path,
            &WorkerPermit::for_test(),
            read_raw_checked,
            || {},
            |file, permit| {
                // Replacement at the old pathname-xattr seam, with equal mtime/size.
                fs::rename(&replacement, &path).unwrap();
                let origin = read_origin(file, Some(permit))?;
                assert_eq!(
                    origin.as_ref().unwrap().path,
                    Path::new("/origin/before.org")
                );
                Ok(origin)
            },
        );
        assert!(result
            .err()
            .unwrap()
            .to_string()
            .contains("changed while loading"));
        let accepted = read_file_snapshot(&path, &WorkerPermit::for_test()).unwrap();
        assert_eq!(accepted.text().unwrap(), "* After!\n");
        assert_eq!(
            accepted.origin.as_ref().unwrap().path,
            Path::new("/origin/after.org")
        );
    }

    #[test]
    fn origin_mutation_before_final_validation_rejects_the_snapshot() {
        let fixture = crate::test_fixtures::FixtureDir::new(&[("file.org", b"* Content\n")]);
        let path = fixture.path().join("file.org");
        let file = fs::File::open(&path).unwrap();
        set_origin(&file, "/origin/before.org");
        // Force a known old mtime; the injected metadata mutation has a distinct stamp
        // without waiting for a clock tick or for another thread to be scheduled.
        file.set_times(FileTimes::new().set_modified(std::time::SystemTime::UNIX_EPOCH))
            .unwrap();
        let result = read_file_snapshot_with_origin(
            &path,
            &WorkerPermit::for_test(),
            read_raw_checked,
            || {},
            |file, permit| {
                let origin = read_origin(file, Some(permit))?;
                set_origin(file, "/origin/after.org");
                file.set_times(FileTimes::new().set_modified(
                    std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1),
                ))?;
                Ok(origin)
            },
        );
        assert!(result
            .err()
            .unwrap()
            .to_string()
            .contains("changed while loading"));
    }

    #[test]
    fn metadata_prefix_bounds_lines_and_bytes_and_reuses_the_stamp() {
        let fixture = crate::test_fixtures::FixtureDir::new(&[(
            "prefix.org",
            b"#+title: First\nsecond\nthird\n",
        )]);
        let path = fixture.path().join("prefix.org");
        let permit = WorkerPermit::for_test();
        let prefix = read_file_prefix(&path, &permit, 64 * 1024, 2, None).unwrap();
        assert_eq!(
            prefix.bytes.as_deref(),
            Some(&b"#+title: First\nsecond\n"[..])
        );
        assert!(
            read_file_prefix(&path, &permit, 64 * 1024, 2, Some(&prefix.stamp))
                .unwrap()
                .bytes
                .is_none()
        );
        let limited = read_file_prefix(&path, &permit, 5, 256, None).unwrap();
        assert_eq!(limited.bytes.as_deref(), Some(&b"#+tit"[..]));
        fs::write(&path, b"#+title: Replacement title\n").unwrap();
        let changed =
            read_file_prefix(&path, &permit, 64 * 1024, 256, Some(&prefix.stamp)).unwrap();
        assert_ne!(changed.stamp, prefix.stamp);
        assert_eq!(
            changed.bytes.as_deref(),
            Some(&b"#+title: Replacement title\n"[..])
        );
        assert!(read_file_prefix(fixture.path(), &permit, 65536, 256, None).is_err());
        assert!(read_file_prefix(
            &fixture.path().join("missing.org"),
            &permit,
            65536,
            256,
            None
        )
        .is_err());
    }

    #[test]
    fn content_detection_uses_loaded_bytes_and_preserves_explicit_mode() {
        let fixture = crate::test_fixtures::FixtureDir::new(&[(
            "script",
            b"#!/usr/bin/env -S python3 -u\nprint(42)\n",
        )]);
        let path = fixture.path().join("script");
        for preferred in [None, Some(&crate::mode::FUNDAMENTAL_MODE)] {
            let path = path.clone();
            let envelope =
                crate::worker::WorkerJob::spawn("Detected mode fixture", move |permit| {
                    load(&path, None, preferred, 80, Some(permit), |_, _, _, _| {
                        panic!("ordinary snapshot must not reread for content detection")
                    })
                    .map_err(|error| error.to_string())
                })
                .wait_result()
                .unwrap();
            assert_eq!(
                envelope.mode,
                preferred.unwrap_or(&crate::mode::PYTHON_MODE)
            );
            assert!(envelope.resource.text().unwrap().contains("print(42)"));
        }
    }

    #[test]
    fn ordinary_snapshot_keeps_bytes_and_stamp_from_one_generation() {
        let fixture = crate::test_fixtures::FixtureDir::new(&[("notes.org", b"* Original\n")]);
        let path = fixture.path().join("notes.org");
        let load_path = path.clone();
        let envelope = crate::worker::WorkerJob::spawn("Coherent load fixture", move |permit| {
            load(&load_path, None, None, 80, Some(permit), |path, _, _, _| {
                Ok(LoadedText {
                    plain: std::fs::read(path)?,
                    styled: None,
                })
            })
            .map_err(|error| error.to_string())
        })
        .wait_result()
        .unwrap();
        assert_eq!(envelope.resource.text().unwrap(), "* Original\n");
        let current = crate::resource::FileStamp::from_metadata(&std::fs::metadata(&path).unwrap());
        assert_eq!(envelope.resource.file_stamp.as_ref(), Some(&current));
        assert!(!envelope
            .resource
            .observe_disk(&crate::resource::DiskState::Present(current)));
    }

    #[test]
    fn ordinary_disk_loading_requires_a_worker_permit() {
        let fixture = crate::test_fixtures::FixtureDir::new(&[("notes.org", b"* File\n")]);
        let path = fixture.path().join("notes.org");
        let result = load(&path, None, None, 80, None, |_, _, _, _| {
            panic!("raw loader must not run without a worker")
        });
        assert!(matches!(
            result,
            Err(error) if error.to_string() == "resource loading requires a worker"
        ));
    }

    #[test]
    fn bounded_snapshots_accept_exact_limit_and_reject_one_extra_byte() {
        let fixture = crate::test_fixtures::FixtureDir::new(&[("exact", b"abc"), ("empty", b"")]);
        let permit = WorkerPermit::for_test();
        let path = fixture.path().join("exact");
        let exact = read_file_snapshot_bounded(&path, &permit, 3).unwrap();
        assert_eq!(exact.text().unwrap(), "abc");
        let error = read_file_snapshot_bounded(&path, &permit, 2).err().unwrap();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(read_file_snapshot_bounded(&fixture.path().join("empty"), &permit, 0).is_ok());
        assert!(read_file_snapshot_bounded(fixture.path(), &permit, 100).is_err());
    }

    #[test]
    fn bounded_reads_reject_growth_and_snapshot_replacement() {
        let fixture = crate::test_fixtures::FixtureDir::new(&[("file", b"abc")]);
        let path = fixture.path().join("file");
        let permit = WorkerPermit::for_test();
        let result = read_file_snapshot_after(
            &path,
            &permit,
            |file, permit| {
                // Grow the already-open file after its initial metadata capture.
                fs::write(&path, b"abcd")?;
                read_raw_checked_bounded(file, permit, Some(3))
            },
            || {},
        );
        assert_eq!(result.err().unwrap().kind(), io::ErrorKind::InvalidData);
        fs::write(&path, b"abc").unwrap();
        let result = read_file_snapshot_after(
            &path,
            &permit,
            |file, permit| read_raw_checked_bounded(file, permit, Some(3)),
            || {
                let replacement = fixture.path().join("replacement");
                fs::write(&replacement, b"xyz").unwrap();
                fs::rename(replacement, &path).unwrap();
            },
        );
        assert!(result
            .err()
            .unwrap()
            .to_string()
            .contains("changed while loading"));
    }

    #[test]
    fn initial_text_loading_keeps_binary_and_invalid_utf8_policy() {
        let mut invalid = vec![b'a'; 100];
        invalid[50] = 0xff;
        let fixture = crate::test_fixtures::FixtureDir::new(&[
            ("source.rs", &invalid),
            ("binary.rs", b"\0binary"),
        ]);
        let path = fixture.path().join("source.rs");
        let load_path = path.clone();
        let envelope = crate::worker::WorkerJob::spawn("Text policy fixture", move |permit| {
            load(&load_path, None, None, 80, Some(permit), |_, _, _, _| {
                unreachable!("ordinary files use the captured text reader")
            })
            .map_err(|error| error.to_string())
        })
        .wait_result()
        .unwrap();
        let text = envelope.resource.text().unwrap();
        assert_eq!(text.as_bytes()[50], b'?');

        let binary_path = fixture.path().join("binary.rs");
        let result = crate::worker::WorkerJob::spawn("Binary policy fixture", move |permit| {
            load(&binary_path, None, None, 80, Some(permit), |_, _, _, _| {
                unreachable!("ordinary files use the captured text reader")
            })
            .map_err(|error| error.to_string())
        })
        .wait_result();
        let error = match result {
            Err(error) => error,
            Ok(_) => panic!("binary resource was admitted"),
        };
        assert!(error.contains("binary file"), "{error}");
    }

    #[test]
    fn write_after_read_is_rejected_even_when_size_and_mtime_match() {
        let fixture = crate::test_fixtures::FixtureDir::new(&[("notes.org", b"* Before\n")]);
        let path = fixture.path().join("notes.org");
        let old_modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        let load_path = path.clone();
        let result = crate::worker::WorkerJob::spawn("Coherent write race", move |permit| {
            read_text_file_snapshot_after(&load_path, permit, || {
                std::thread::sleep(std::time::Duration::from_millis(20));
                let file = std::fs::OpenOptions::new()
                    .write(true)
                    .open(&load_path)
                    .unwrap();
                use std::io::Write;
                let mut file = file;
                file.write_all(b"* After!\n").unwrap();
                file.set_times(FileTimes::new().set_modified(old_modified))
                    .unwrap();
            })
            .map_err(|error| error.to_string())
        })
        .wait_result();
        assert!(result.is_err(), "mismatched bytes and stamp were admitted");
        assert_eq!(
            std::fs::metadata(&path).unwrap().len(),
            b"* Before\n".len() as u64
        );
    }

    #[test]
    fn atomic_replacement_with_equal_size_and_mtime_is_rejected() {
        let fixture = crate::test_fixtures::FixtureDir::new(&[("notes.org", b"* Before\n")]);
        let path = fixture.path().join("notes.org");
        let old_modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        let replacement = fixture.path().join("replacement.org");
        let load_path = path.clone();
        let result = crate::worker::WorkerJob::spawn("Coherent replacement race", move |permit| {
            read_text_file_snapshot_after(&load_path, permit, || {
                std::fs::write(&replacement, b"* After!\n").unwrap();
                std::fs::File::open(&replacement)
                    .unwrap()
                    .set_times(FileTimes::new().set_modified(old_modified))
                    .unwrap();
                std::fs::rename(&replacement, &load_path).unwrap();
            })
            .map_err(|error| error.to_string())
        })
        .wait_result();
        assert!(result.is_err(), "atomic replacement was admitted");
        assert_eq!(std::fs::read(&path).unwrap(), b"* After!\n");
    }

    #[test]
    fn nonregular_path_is_rejected_without_blocking_open() {
        let fixture = crate::test_fixtures::FixtureDir::new(&[]);
        std::fs::create_dir_all(fixture.path()).unwrap();
        let path = fixture.path().join("pipe");
        let cpath = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        // SAFETY: the path remains valid for the call and mode is restricted.
        assert_eq!(unsafe { libc::mkfifo(cpath.as_ptr(), 0o600) }, 0);
        let read_path = path.clone();
        let job = crate::worker::WorkerJob::spawn("Reject FIFO resource", move |permit| {
            read_file_snapshot(&read_path, permit).map_err(|error| error.to_string())
        });
        let (send, receive) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("ov-test-nonregular-reader-waiter".to_owned())
            .spawn(move || {
                let _ = send.send(job.wait_result());
            })
            .unwrap();
        let result = receive
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("opening a nonregular path blocked the loading worker");
        assert!(result.is_err(), "a FIFO was admitted as a file resource");
    }

    #[test]
    fn ordinary_fifo_dispatch_uses_the_nonblocking_snapshot_reader() {
        let fixture = crate::test_fixtures::FixtureDir::new(&[]);
        std::fs::create_dir_all(fixture.path()).unwrap();
        let path = fixture.path().join("pipe.org");
        let cpath = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        // SAFETY: the path remains valid for the call and mode is restricted.
        assert_eq!(unsafe { libc::mkfifo(cpath.as_ptr(), 0o600) }, 0);
        let load_path = path.clone();
        let job = crate::worker::WorkerJob::spawn("Reject ordinary FIFO", move |permit| {
            load(&load_path, None, None, 80, Some(permit), |_, _, _, _| {
                panic!("ordinary FIFO reached the raw loader")
            })
            .map(|_| ())
            .map_err(|error| error.to_string())
        });
        let (send, receive) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("ov-test-ordinary-fifo-loader".to_owned())
            .spawn(move || {
                let _ = send.send(job.wait_result());
            })
            .unwrap();
        let result = receive
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("ordinary FIFO dispatch blocked in a raw open");
        assert!(result.is_err(), "a FIFO was admitted as an ordinary file");
    }

    #[test]
    fn mounted_alias_load_keeps_physical_origin_and_canonical_link_namespace() {
        let fixture = crate::test_fixtures::FixtureDir::new(&[(
            "mount/notes/C1/index.org",
            b"* Member\nBody\n",
        )]);
        let root = fixture.path().to_owned();
        let canonical = root.join("mount/notes/C1/index.org");
        std::fs::create_dir_all(canonical.parent().unwrap()).unwrap();
        std::fs::write(&canonical, "* Member\nBody\n").unwrap();
        symlink("notes/C1", root.join("mount/C1")).unwrap();
        let physical = root.join("external-notes/C1/index.org");
        let metadata = serde_json::to_vec(&serde_json::json!({"path":physical,"cwd":physical.parent(),"repository":root.join("external-notes"),"link_repository":root.join("project")})).unwrap();
        let cpath = std::ffi::CString::new(canonical.as_os_str().as_bytes()).unwrap();
        // SAFETY: valid C strings and metadata bytes remain alive for the call.
        assert_eq!(
            unsafe {
                libc::setxattr(
                    cpath.as_ptr(),
                    c"user.ov.origin".as_ptr(),
                    metadata.as_ptr().cast(),
                    metadata.len(),
                    0,
                )
            },
            0
        );
        let alias = root.join("mount/C1/index.org");
        let loaded = crate::worker::WorkerJob::spawn("Mounted load fixture", move |permit| {
            load(&alias, None, None, 100, Some(permit), |path, _, _, _| {
                Ok(LoadedText {
                    plain: std::fs::read(path)?,
                    styled: None,
                })
            })
            .map_err(|error| error.to_string())
        })
        .wait_result()
        .unwrap();
        assert_eq!(loaded.path, canonical);
        assert_eq!(loaded.resource.backing_path.as_ref(), Some(&canonical));
        let origin = loaded.resource.origin.as_ref().unwrap();
        assert_eq!(origin.path, physical);
        assert_eq!(origin.link_repository.as_ref(), Some(&root.join("project")));
        let origins = crate::document::origins::Origins::identity(
            loaded.resource.text().unwrap(),
            &loaded.path,
            loaded.resource.clone(),
        );
        assert_eq!(origins.resolve(0).unwrap().source.path, physical);
    }
}
