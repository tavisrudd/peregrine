use super::*;
use crate::test_fixtures::replace_preserving_mtime;
use std::fs::FileTimes;
use std::os::unix::{ffi::OsStrExt, fs::symlink};

pub(crate) fn bounded_after(
    path: &Path,
    permit: &WorkerPermit,
    limit: usize,
    after_read: impl FnOnce(),
) -> io::Result<Arc<ResourceData>> {
    read_file_snapshot_after(
        path,
        permit,
        |file, permit| read_raw_checked_bounded(file, permit, Some(limit)),
        after_read,
    )
}

pub(crate) fn fifo(path: &Path) {
    let cpath = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
    // SAFETY: the path remains valid for the call and mode is restricted.
    assert_eq!(unsafe { libc::mkfifo(cpath.as_ptr(), 0o600) }, 0);
}

pub(crate) fn wait_for_rejection(job: crate::worker::WorkerJob<()>) -> Result<(), String> {
    let (send, receive) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("pere-test-fifo-loader".to_owned())
        .spawn(move || {
            let _ = send.send(job.wait_result());
        })
        .unwrap();
    receive
        .recv_timeout(std::time::Duration::from_secs(2))
        .expect("opening a FIFO blocked the loading worker")
}

fn set_origin(file: &fs::File, physical: &str) {
    use std::os::fd::AsRawFd;
    let bytes = serde_json::to_vec(&serde_json::json!({"path":physical,"cwd":"/origin"})).unwrap();
    // SAFETY: the open descriptor and immutable JSON buffer outlive the call.
    assert_eq!(
        unsafe {
            libc::fsetxattr(
                file.as_raw_fd(),
                c"user.pere.origin".as_ptr(),
                bytes.as_ptr().cast(),
                bytes.len(),
                0,
            )
        },
        0
    );
}

#[test]
fn absent_and_invalid_origin_data() {
    let fixture = crate::test_fixtures::FixtureDir::new(&[("file.org", b"text")]);
    let file = fs::File::open(fixture.path().join("file.org")).unwrap();
    let permit = WorkerPermit::for_test();
    assert!(read_origin(&file, Some(&permit)).unwrap().is_none());
    rustix::fs::fsetxattr(
        &file,
        c"user.pere.origin",
        b"invalid",
        rustix::fs::XattrFlags::empty(),
    )
    .unwrap();
    assert!(read_origin(&file, Some(&permit)).is_err());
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
    let changed = read_file_prefix(&path, &permit, 64 * 1024, 256, Some(&prefix.stamp)).unwrap();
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
        let envelope = crate::worker::WorkerJob::spawn("Detected mode fixture", move |permit| {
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
    let result = bounded_after(&path, &permit, 3, || {
        let replacement = fixture.path().join("replacement");
        fs::write(&replacement, b"xyz").unwrap();
        fs::rename(replacement, &path).unwrap();
    });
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
    let load_path = path.clone();
    let result = crate::worker::WorkerJob::spawn("Coherent replacement race", move |permit| {
        read_text_file_snapshot_after(&load_path, permit, || {
            replace_preserving_mtime(&load_path, b"* After!\n", old_modified);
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
    fifo(&path);
    let read_path = path.clone();
    let job = crate::worker::WorkerJob::spawn("Reject FIFO resource", move |permit| {
        read_file_snapshot(&read_path, permit)
            .map(|_| ())
            .map_err(|error| error.to_string())
    });
    let result = wait_for_rejection(job);
    assert!(result.is_err(), "a FIFO was admitted as a file resource");
}

#[test]
fn ordinary_fifo_dispatch_uses_the_nonblocking_snapshot_reader() {
    let fixture = crate::test_fixtures::FixtureDir::new(&[]);
    std::fs::create_dir_all(fixture.path()).unwrap();
    let path = fixture.path().join("pipe.org");
    fifo(&path);
    let load_path = path.clone();
    let job = crate::worker::WorkerJob::spawn("Reject ordinary FIFO", move |permit| {
        load(&load_path, None, None, 80, Some(permit), |_, _, _, _| {
            panic!("ordinary FIFO reached the raw loader")
        })
        .map(|_| ())
        .map_err(|error| error.to_string())
    });
    let result = wait_for_rejection(job);
    assert!(result.is_err(), "a FIFO was admitted as an ordinary file");
}

#[test]
fn mounted_alias_load_keeps_physical_origin_and_canonical_link_namespace() {
    let fixture =
        crate::test_fixtures::FixtureDir::new(&[("mount/notes/C1/index.org", b"* Member\nBody\n")]);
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
                c"user.pere.origin".as_ptr(),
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
