//! Initial navigation intents shared by CLI routing and window adapters.
//! These values do not prove source positions or grant installation authority.

pub(crate) enum InitialTarget {
    Jump(JumpTarget),
    Search(String),
}

pub(crate) enum JumpTarget {
    Line(usize),
    Id(String),
    Heading(String),
    Anchor(String),
}

/// A physical source location parsed from a file argument. Columns count
/// Unicode scalar values, as picker text and JSONL results do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PathLocation {
    pub(crate) path: std::path::PathBuf,
    pub(crate) line: usize,
    pub(crate) column: usize,
}

/// An existing literal filename always wins over numeric suffix syntax.
/// A missing or incomplete seed is ordinary picker query text.
pub(crate) fn path_location(seed: &std::path::Path) -> Option<PathLocation> {
    use std::os::unix::ffi::OsStrExt;
    if seed.is_file() {
        return None;
    }
    let raw = seed.as_os_str().as_bytes();
    let last = raw.iter().rposition(|byte| *byte == b':')?;
    let number = |bytes: &[u8]| -> Option<usize> {
        (!bytes.is_empty() && bytes.iter().all(u8::is_ascii_digit))
            .then(|| std::str::from_utf8(bytes).ok()?.parse::<usize>().ok())
            .flatten()
            .filter(|value| *value > 0)
    };
    let trailing = number(&raw[last + 1..])?;
    let prefix = std::path::Path::new(std::ffi::OsStr::from_bytes(&raw[..last]));
    if prefix.is_file() {
        return Some(PathLocation {
            path: prefix.to_owned(),
            line: trailing,
            column: 1,
        });
    }
    let middle = raw[..last].iter().rposition(|byte| *byte == b':')?;
    let line = number(&raw[middle + 1..last])?;
    let path = std::path::Path::new(std::ffi::OsStr::from_bytes(&raw[..middle]));
    path.is_file().then(|| PathLocation {
        path: path.to_owned(),
        line,
        column: trailing,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_fixtures::FixtureDir;
    use std::os::unix::ffi::{OsStrExt, OsStringExt};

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
                    path_location(std::path::Path::new(std::ffi::OsStr::from_bytes(&seed)))
                        .unwrap();
                assert_eq!((parsed.path, parsed.line, parsed.column), (odd, 2, 3));
            }
            Err(error) if error.raw_os_error() == Some(libc::EILSEQ) => {}
            Err(error) => panic!("raw filename fixture failed: {error}"),
        }
    }
}
