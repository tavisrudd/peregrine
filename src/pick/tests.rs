use super::*;

use crate::position::SourceHint;
use crate::selection::CandidateId;
fn options(cwd: &Path, format: Format) -> Options {
    Options {
        single: false,
        format,
        types: Types::DEFAULT,
        invocation_cwd: cwd.to_owned(),
        initial_query: String::new(),
        resume: None,
    }
}
fn candidate(target: Target) -> Arc<Candidate> {
    Arc::new(Candidate {
        id: CandidateId {
            producer: "test",
            key: Arc::from(b"opaque".as_slice()),
        },
        target,
        label: "Label is not a coordinate".to_owned(),
    })
}
fn location(path: &Path, byte: usize) -> Arc<Candidate> {
    candidate(Target::Location {
        path: path.to_owned(),
        hint: SourceHint {
            byte,
            stamp: crate::resource::FileStamp::from_metadata(&std::fs::metadata(path).unwrap()),
        },
    })
}
#[test]
fn validates_physical_unicode_crlf_and_toggle_order() {
    let fixture = crate::test_fixtures::FixtureDir::new(&[("a", "α\té\r\nsecond\n".as_bytes())]);
    let path = fixture.path().join("a");
    let candidates = [
        location(&path, 3),
        candidate(Target::File(path.clone())),
        location(&path, 7),
    ];
    let accepted = validate_and_encode(
        &candidates,
        &options(fixture.path(), Format::Text),
        &WorkerPermit::for_test(),
    )
    .unwrap();
    assert_eq!(accepted.bytes, b"a:1:3\na\na:2:1\n");
    std::assert_matches!(
        accepted.results[0],
        PickResult::Location {
            byte: 3,
            line: 1,
            column: 3,
            ..
        }
    );
}
#[test]
fn rejects_stale_missing_and_interior_utf8_without_records() {
    let fixture = crate::test_fixtures::FixtureDir::new(&[("a", "α".as_bytes()), ("b", b"old")]);
    let a = fixture.path().join("a");
    let b = fixture.path().join("b");
    let opts = options(fixture.path(), Format::Jsonl);
    let permit = WorkerPermit::for_test();
    assert!(validate_and_encode(&[location(&a, 1)], &opts, &permit).is_err());
    let stale = location(&b, 0);
    std::fs::write(&b, b"changed").unwrap();
    assert!(
        validate_and_encode(&[candidate(Target::File(a.clone())), stale], &opts, &permit).is_err()
    );
    std::fs::remove_file(&a).unwrap();
    assert!(validate_and_encode(&[candidate(Target::File(a))], &opts, &permit).is_err());
    assert!(
        validate_and_encode(
            &[candidate(Target::File(fixture.path().to_owned()))],
            &opts,
            &permit
        )
        .is_err()
    );
}
#[test]
fn text_preflight_and_paths0_keep_all_or_nothing() {
    let results = [
        PickResult::File {
            path: "/root/good".into(),
        },
        PickResult::File {
            path: "/root/bad\nname".into(),
        },
    ];
    assert!(encode(&results, Format::Text, Path::new("/root")).is_err());
    assert_eq!(
        encode(&results, Format::Paths0, Path::new("/root")).unwrap(),
        b"/root/good\0/root/bad\nname\0"
    );
    let location = PickResult::Location {
        path: "/root/good".into(),
        byte: 0,
        line: 1,
        column: 1,
    };
    assert!(
        encode(
            &[results[0].clone(), location],
            Format::Paths0,
            Path::new("/root")
        )
        .is_err()
    );
    let spelling = PickResult::File {
        path: "/root/link/.././a".into(),
    };
    assert_eq!(
        encode(&[spelling], Format::Text, Path::new("/root")).unwrap(),
        b"link/.././a\n"
    );
}
#[test]
fn mixed_directory_file_and_location_keep_types_order_and_coordinates() {
    let fixture = crate::test_fixtures::FixtureDir::new(&[("child/a", "α\n".as_bytes())]);
    let directory = fixture.path().join("child");
    let file = directory.join("a");
    let members = [
        candidate(Target::Directory(directory.clone())),
        location(&file, 2),
        candidate(Target::File(file.clone())),
    ];
    let mut opts = options(fixture.path(), Format::Jsonl);
    opts.types.insert(Types::DIRECTORY);
    let accepted = validate_and_encode(&members, &opts, &WorkerPermit::for_test()).unwrap();
    let records: Vec<serde_json::Value> = accepted
        .bytes
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
        .map(|line| serde_json::from_slice(line).unwrap())
        .collect();
    assert_eq!(
        records
            .iter()
            .map(|record| record["kind"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["directory", "location", "file"]
    );
    assert_eq!(records[1]["byte"], 2);
    assert_eq!(records[1]["line"], 1);
    assert_eq!(records[1]["column"], 2);
    assert_eq!(
        encode(&accepted.results, Format::Text, fixture.path()).unwrap(),
        b"child\nchild/a:1:2\nchild/a\n"
    );
    assert!(
        validate_and_encode(
            &members,
            &options(fixture.path(), Format::Jsonl),
            &WorkerPermit::for_test()
        )
        .is_ok()
    );
    opts.types = Types::FILE;
    opts.types.insert(Types::LOCATION);
    assert!(validate_and_encode(&members, &opts, &WorkerPermit::for_test()).is_err());
    // Directories only: the file and the location collapse into the
    // directory already collected.
    opts.types = Types::DIRECTORY;
    let collapsed = validate_and_encode(&members, &opts, &WorkerPermit::for_test()).unwrap();
    assert_eq!(
        collapsed.results,
        [PickResult::Directory {
            path: directory.clone()
        }]
    );
    opts.types = Types::DEFAULT;
    opts.types.insert(Types::DIRECTORY);
    let changed_directory = [
        candidate(Target::Directory(file.clone())),
        location(&file, 2),
    ];
    assert!(validate_and_encode(&changed_directory, &opts, &WorkerPermit::for_test()).is_err());
    let only_paths = [
        candidate(Target::Directory(directory.clone())),
        candidate(Target::File(file)),
    ];
    opts.types.insert(Types::FILE);
    opts.format = Format::Paths0;
    let paths = validate_and_encode(&only_paths, &opts, &WorkerPermit::for_test()).unwrap();
    assert_eq!(
        paths.bytes,
        [
            directory.as_os_str().as_encoded_bytes(),
            &[0],
            only_paths[1].target.path().as_os_str().as_encoded_bytes(),
            &[0]
        ]
        .concat()
    );
    std::fs::remove_dir_all(&directory).unwrap();
    assert!(validate_and_encode(&only_paths, &opts, &WorkerPermit::for_test()).is_err());
}
#[test]
#[cfg(unix)]
fn jsonl_retains_raw_filename_bytes_and_explicit_coordinate_units() {
    use std::os::unix::ffi::OsStringExt;
    let results = [
        PickResult::File {
            path: OsString::from_vec(b"/a\xff".to_vec()).into(),
        },
        PickResult::Location {
            path: "/α".into(),
            byte: 2,
            line: 3,
            column: 4,
        },
    ];
    let bytes = encode(&results, Format::Jsonl, Path::new("/")).unwrap();
    let records: Vec<serde_json::Value> = bytes
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
        .map(|line| serde_json::from_slice(line).unwrap())
        .collect();
    assert_eq!(records[0]["path_bytes_base64"], "L2H/");
    assert!(records[0].get("path").is_none());
    assert_eq!(records[1]["kind"], "location");
    assert_eq!(records[1]["path"], "/α");
    assert_eq!(records[1]["column_unit"], "unicode-scalar");
    assert_eq!(records[1]["byte"], 2);
    assert!(encode(&results, Format::Text, Path::new("/")).is_err());
}

#[test]
#[cfg(unix)]
fn validation_preserves_symlink_parent_lookup_and_relative_spelling() {
    use std::os::unix::fs::symlink;
    let fixture = crate::test_fixtures::FixtureDir::new(&[
        ("base/a", b"wrong"),
        ("other/a", b"target"),
        ("other/deep/marker", b""),
    ]);
    let base = fixture.path().join("base");
    symlink("../other/deep", base.join("link")).unwrap();
    let spelling = base.join("link/../a");
    let chosen = location(&spelling, 6);
    let accepted = validate_and_encode(
        &[chosen],
        &options(&base, Format::Text),
        &WorkerPermit::for_test(),
    )
    .unwrap();
    assert_eq!(accepted.bytes, b"link/../a:1:7\n");
    assert_eq!(accepted.results[0].path().as_os_str(), spelling.as_os_str());
    let relative = candidate(Target::File("link/../a".into()));
    let accepted = validate_and_encode(
        &[relative],
        &options(&base, Format::Paths0),
        &WorkerPermit::for_test(),
    )
    .unwrap();
    assert_eq!(accepted.results[0].path().as_os_str(), spelling.as_os_str());
}

#[test]
fn location_rejects_invalid_utf8_and_paths0_before_reading() {
    let fixture = crate::test_fixtures::FixtureDir::new(&[("a", b"bad\xff")]);
    let path = fixture.path().join("a");
    let chosen = location(&path, 0);
    assert!(
        validate_and_encode(
            std::slice::from_ref(&chosen),
            &options(fixture.path(), Format::Jsonl),
            &WorkerPermit::for_test(),
        )
        .is_err()
    );
    std::fs::remove_file(&path).unwrap();
    let error = validate_and_encode(
        &[chosen],
        &options(fixture.path(), Format::Paths0),
        &WorkerPermit::for_test(),
    )
    .err()
    .unwrap();
    assert!(error.contains("paths0 accepts paths only"));
}

#[test]
fn validation_notice_keeps_reason_visible_and_sanitizes_path() {
    let message = member_error(
        Path::new("/long/cache/path/bad\nname\x1b.txt"),
        "file changed since search",
    );
    assert!(message.starts_with("file changed since search:"));
    assert!(!message.contains('/'));
    assert!(!message.chars().any(char::is_control));
}
#[test]
fn directory_only_policy_returns_a_picked_files_directory() {
    let fixture = crate::test_fixtures::FixtureDir::new(&[
        ("one/a", b"a\n".as_slice()),
        ("one/b", b"b\n".as_slice()),
        ("two/c", b"c\n".as_slice()),
    ]);
    let one = fixture.path().join("one");
    let two = fixture.path().join("two");
    let mut opts = options(fixture.path(), Format::Text);
    opts.types = Types::DIRECTORY;
    let permit = WorkerPermit::for_test();
    let accepted = validate_and_encode(
        &[
            candidate(Target::File(one.join("a"))),
            location(&one.join("b"), 1),
            candidate(Target::File(two.join("c"))),
        ],
        &opts,
        &permit,
    )
    .unwrap();
    assert_eq!(accepted.bytes, b"one\ntwo\n");
    // A file under directories and locations returns its directory.
    opts.types.insert(Types::LOCATION);
    let accepted =
        validate_and_encode(&[candidate(Target::File(two.join("c")))], &opts, &permit).unwrap();
    assert_eq!(accepted.bytes, b"two\n");
    // Policies that permit files keep refusing what they exclude.
    opts.types = Types::PATHS;
    assert!(validate_and_encode(&[location(&one.join("a"), 0)], &opts, &permit).is_err());
    opts.types = Types::FILE;
    assert!(validate_and_encode(&[candidate(Target::Directory(one))], &opts, &permit).is_err());
}
#[test]
fn lighter_names_types_only_when_not_the_formats_default() {
    let mut opts = options(Path::new("/"), Format::Text);
    assert_eq!(opts.lighter(), "Pick");
    opts.types = Types::DIRECTORY;
    assert_eq!(opts.lighter(), "Pick: directory");
    opts.types = Types::LOCATION.union(Types::FILE);
    assert_eq!(opts.lighter(), "Pick: file,location");
    opts.format = Format::Paths0;
    opts.types = Types::PATHS;
    assert_eq!(opts.lighter(), "Pick");
    opts.format = Format::Jsonl;
    assert_eq!(opts.lighter(), "Pick: file,directory");
}
