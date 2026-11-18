use super::*;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;

/// A path that contains and ends in a tab, holds a newline and is not UTF-8.
fn awkward() -> PathBuf {
    PathBuf::from(OsStr::from_bytes(b"/tmp/a\tb\nc\xff d\t"))
}

fn full() -> SessionResult {
    SessionResult {
        intent: Intent::Cd,
        cwd: Some(PathBuf::from(OsStr::from_bytes(b"/tmp/dir\twith tab\t"))),
        selections: vec![
            Selection::File(awkward()),
            Selection::Directory(PathBuf::from("/tmp/dir")),
            Selection::Location {
                path: awkward(),
                line: 3,
                column: 7,
                byte: 42,
                stale: false,
            },
            Selection::Location {
                path: PathBuf::from("/tmp/changed.rs"),
                line: 1,
                column: 1,
                byte: 0,
                stale: true,
            },
        ],
        dropped: 2,
        implicit: false,
    }
}

#[test]
fn nul_round_trips_awkward_paths() {
    let result = full();
    let bytes = encode(&result, Format::Nul);
    assert!(bytes.starts_with(b"peregrine-result\t1\0intent\tcd\0cwd\t/tmp/dir\twith tab\t\0"));
    // The path runs to the end of its record: its trailing tab survives.
    assert!(
        bytes
            .windows(b"location\t3\t7\t42\t/tmp/a\tb\nc\xff d\t\0".len())
            .any(|window| window == b"location\t3\t7\t42\t/tmp/a\tb\nc\xff d\t\0")
    );
    assert!(bytes.ends_with(b"location-stale\t1\t1\t0\t/tmp/changed.rs\0meta.dropped\t2\0"));
    assert_eq!(decode(&bytes, Format::Nul).unwrap(), result);
}

#[test]
fn jsonl_round_trips_awkward_paths() {
    let result = full();
    let bytes = encode(&result, Format::Jsonl);
    let text = std::str::from_utf8(&bytes).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines[0], r#"{"kind":"peregrine-result","version":1}"#);
    assert_eq!(lines[1], r#"{"kind":"intent","intent":"cd"}"#);
    // A non-UTF-8 path has only its bytes; a UTF-8 one also its text.
    assert!(!lines[3].contains(r#""path":"#), "{}", lines[3]);
    assert!(lines[6].contains(r#""path":"/tmp/changed.rs""#));
    assert!(lines[6].contains(r#""stale":true"#));
    assert_eq!(lines[7], r#"{"kind":"meta.dropped","count":2}"#);
    assert_eq!(decode(&bytes, Format::Jsonl).unwrap(), result);
}

/// An implicit target is marked by a `meta.implicit` record, which a
/// caller that does not know it skips like any `meta.` kind.
#[test]
fn implicit_target_round_trips_as_a_meta_record() {
    let result = SessionResult {
        intent: Intent::Cd,
        cwd: Some(PathBuf::from("/tmp")),
        selections: vec![Selection::File(PathBuf::from("/tmp/a.org"))],
        dropped: 0,
        implicit: true,
    };
    let nul = encode(&result, Format::Nul);
    assert!(nul.ends_with(b"file\t/tmp/a.org\0meta.implicit\t1\0"));
    let jsonl = encode(&result, Format::Jsonl);
    assert!(jsonl.ends_with(b"{\"kind\":\"meta.implicit\"}\n"));
    for (bytes, format) in [(nul, Format::Nul), (jsonl, Format::Jsonl)] {
        assert_eq!(decode(&bytes, format).unwrap(), result);
    }
}

#[test]
fn empty_and_cancelled_results() {
    let empty = SessionResult {
        intent: Intent::Quit,
        cwd: Some(PathBuf::from("/tmp")),
        selections: Vec::new(),
        dropped: 0,
        implicit: false,
    };
    assert_eq!(
        encode(&empty, Format::Nul),
        b"peregrine-result\t1\0intent\tquit\0cwd\t/tmp\0"
    );
    for format in [Format::Nul, Format::Jsonl] {
        assert_eq!(decode(&encode(&empty, format), format).unwrap(), empty);
        let cancel = SessionResult::cancel();
        assert_eq!(decode(&encode(&cancel, format), format).unwrap(), cancel);
    }
    assert_eq!(
        encode(&SessionResult::cancel(), Format::Nul),
        b"peregrine-result\t1\0intent\tcancel\0"
    );
}

#[test]
fn decoder_skips_meta_and_rejects_unknown_kinds_and_versions() {
    let base = b"peregrine-result\t1\0intent\tquit\0".to_vec();
    let mut meta = base.clone();
    meta.extend_from_slice(b"meta.future\tanything\0file\t/x\0");
    assert_eq!(
        decode(&meta, Format::Nul).unwrap().selections,
        vec![Selection::File(PathBuf::from("/x"))]
    );
    let mut unknown = base.clone();
    unknown.extend_from_slice(b"range\t1\t2\t/x\0");
    assert!(decode(&unknown, Format::Nul).is_err());
    assert!(decode(b"peregrine-result\t2\0intent\tquit\0", Format::Nul).is_err());
    assert!(decode(b"", Format::Nul).is_err());
}

#[test]
fn result_file_truncates_at_open_and_replaces_at_write() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("result");
    std::fs::write(&path, b"older session").unwrap();
    let file = ResultFile::open(path.clone(), Format::Nul).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"");
    file.write(&full()).unwrap();
    assert_eq!(
        decode(&std::fs::read(&path).unwrap(), Format::Nul).unwrap(),
        full()
    );
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(&path).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    // No temporary file is left beside it.
    let names: Vec<_> = std::fs::read_dir(directory.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(names, vec![std::ffi::OsString::from("result")]);
    // An absent path in an existing directory is accepted and left absent.
    let absent = directory.path().join("absent");
    ResultFile::open(absent.clone(), Format::Jsonl).unwrap();
    assert!(!absent.exists());
}

#[test]
fn result_file_refuses_what_is_not_a_regular_file() {
    let directory = tempfile::tempdir().unwrap();
    let target = directory.path().join("target");
    std::fs::write(&target, b"keep").unwrap();
    let link = directory.path().join("link");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let fifo = directory.path().join("fifo");
    let name = std::ffi::CString::new(fifo.as_os_str().as_bytes()).unwrap();
    // SAFETY: `name` is a NUL-terminated path that outlives the call.
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    for refused in [
        link,
        fifo,
        directory.path().to_owned(),
        PathBuf::from("/dev/null"),
        directory.path().join("missing/result"),
    ] {
        assert!(
            ResultFile::open(refused.clone(), Format::Nul).is_err(),
            "{}",
            refused.display()
        );
    }
    // The symlink's target was not truncated.
    assert_eq!(std::fs::read(&target).unwrap(), b"keep");
}
