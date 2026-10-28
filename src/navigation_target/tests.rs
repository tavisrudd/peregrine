use super::*;
use crate::test_fixtures::FixtureDir;
use std::os::unix::ffi::{OsStrExt, OsStringExt};

#[test]
fn jump_parser_preserves_explicit_target_errors() {
    for (query, message) in [
        ("  ", "--jump needs a line, Org ID, or heading"),
        ("<<>>", "--jump <<anchor>> needs a name"),
        ("line:0", "--jump line: needs a positive raw line number"),
        ("line:-1", "--jump line: needs a positive raw line number"),
        ("id:  ", "--jump id: needs an Org ID"),
        ("heading:  ", "--jump heading: needs text"),
        ("org:", "--jump needs an Org ID after org:"),
    ] {
        assert_eq!(parse_jump(query).err().as_deref(), Some(message));
    }
    assert!(matches!(parse_jump(" line: 7 "), Ok(JumpTarget::Line(7))));
}

#[test]
fn jump_parser_supports_unambiguous_and_explicit_targets() {
    assert!(matches!(parse_jump("42"), Ok(JumpTarget::Line(42))));
    assert!(matches!(parse_jump("line:42"), Ok(JumpTarget::Line(42))));
    assert!(matches!(parse_jump("org:abc"), Ok(JumpTarget::Id(id)) if id == "org:abc"));
    assert!(matches!(parse_jump("id:custom"), Ok(JumpTarget::Id(id)) if id == "custom"));
    assert!(
        matches!(parse_jump("viewer TODO"), Ok(JumpTarget::Heading(text)) if text == "viewer TODO")
    );
    assert!(matches!(parse_jump("heading:42"), Ok(JumpTarget::Heading(text)) if text == "42"));
    assert!(
        matches!(parse_jump("<<needle>>"), Ok(JumpTarget::Anchor(anchor)) if anchor == "needle")
    );
    assert!(parse_jump("<<>>").is_err());
    assert!(parse_jump("0").is_err());
    assert!(parse_jump("id:").is_err());
}

#[test]
fn numeric_suffixes_defer_to_literal_files_and_keep_raw_path_bytes() {
    let files = FixtureDir::new(&[
        ("plain.org", b"text"),
        ("plain.org:3", b"literal"),
        ("plain.org:3:7", b"literal"),
        ("caf\u{e9}.org", b"text"),
    ]);
    let root = files.path();
    assert_eq!(path_location(&root.join("plain.org:3:7")), None);
    assert_eq!(
        path_location(&root.join("plain.org:3:8")),
        Some(PathLocation {
            path: root.join("plain.org:3"),
            line: 8,
            column: 1,
        })
    );
    assert_eq!(
        path_location(&root.join("plain.org:9:7")),
        Some(PathLocation {
            path: root.join("plain.org"),
            line: 9,
            column: 7,
        })
    );
    for suffix in ["", ":", ":0", ":0:2", ":2:0", ":x:2"] {
        assert!(path_location(&root.join(format!("plain.org{suffix}"))).is_none());
    }
    let odd = root.join(std::ffi::OsString::from_vec(b"odd\xff.org".to_vec()));
    match std::fs::write(&odd, b"text") {
        Ok(()) => {
            let mut seed = odd.as_os_str().as_bytes().to_vec();
            seed.extend_from_slice(b":2:3");
            let parsed =
                path_location(std::path::Path::new(std::ffi::OsStr::from_bytes(&seed))).unwrap();
            assert_eq!((parsed.path, parsed.line, parsed.column), (odd, 2, 3));
        }
        Err(error) if error.raw_os_error() == Some(libc::EILSEQ) => {}
        Err(error) => panic!("raw filename fixture failed: {error}"),
    }
}

#[test]
fn source_coordinates_clamp_unicode_columns_and_trailing_newline_eof() {
    let resource = crate::resource::ResourceData::new("aé\r\nlast\n".as_bytes().to_vec(), None);
    let permit = crate::worker::WorkerPermit::for_test();
    let second = ResolvedSource::at(&resource, 1, 99, &permit)
        .unwrap()
        .unwrap();
    assert_eq!((second.line, second.column, second.exact.byte()), (1, 3, 3));
    let eof = ResolvedSource::at(&resource, 99, 99, &permit)
        .unwrap()
        .unwrap();
    assert_eq!((eof.line, eof.column, eof.exact.byte()), (3, 1, 10));
    assert!(eof.exact.belongs_to(&resource));
}
