//! Initial navigation intents shared by CLI routing and window adapters.
//! The unresolved target grants no position authority; a loading worker
//! resolves source coordinates against its immutable resource.

pub(crate) enum InitialTarget {
    Jump(JumpTarget),
    Search(String),
    Source { line: usize, column: usize },
}

/// A physical source point resolved against the immutable resource being opened.
#[derive(Clone)]
pub(crate) struct ResolvedSource {
    pub(crate) exact: crate::position::LiteralPosition,
    pub(crate) line: usize,
    pub(crate) column: usize,
    pub(crate) prepared: Option<crate::document::PreparedPosition>,
}

impl ResolvedSource {
    pub(crate) fn at(
        resource: &std::sync::Arc<crate::resource::ResourceData>,
        line: usize,
        column: usize,
        permit: &crate::worker::WorkerPermit,
    ) -> Result<Option<Self>, String> {
        let Some((byte, line, column)) = resource.checked_line_column(line, column, permit)? else {
            return Ok(None);
        };
        Ok(
            crate::position::LiteralPosition::new(
                resource,
                byte,
                crate::document::Affinity::Before,
            )
            .map(|exact| Self {
                exact,
                line,
                column,
                prepared: None,
            }),
        )
    }

    pub(crate) fn in_document(
        document: &crate::document::OutlineDocument,
        path: &std::path::Path,
        line: usize,
        column: usize,
        permit: &crate::worker::WorkerPermit,
    ) -> Result<Option<Self>, String> {
        let mut source = match Self::at(document.resource(), line, column, permit)? {
            Some(source) => source,
            None => return Ok(None),
        };
        let origin = crate::document::origins::Origin {
            source: std::sync::Arc::new(crate::document::origins::Snapshot {
                path: path.to_owned(),
                resource: document.resource().clone(),
            }),
            offset: source.exact.byte(),
        };
        let rebased = document.origins().rebase(&origin, permit)?.or_else(|| {
            document
                .origins()
                .end_position(document.len())
                .filter(|end| {
                    end.offset == origin.offset
                        && std::sync::Arc::ptr_eq(&end.source.resource, &origin.source.resource)
                })
                .map(|_| document.len())
        });
        source.prepared =
            rebased.and_then(|byte| document.position(byte, crate::document::Affinity::Before));
        if source.prepared.is_none() {
            return Err("source position has no prepared-text correspondence".to_owned());
        }
        Ok(Some(source))
    }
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
    let raw = seed.as_os_str().as_bytes();
    let last = raw.iter().rposition(|byte| *byte == b':')?;
    let number = |bytes: &[u8]| -> Option<usize> {
        (!bytes.is_empty() && bytes.iter().all(u8::is_ascii_digit))
            .then(|| std::str::from_utf8(bytes).ok()?.parse::<usize>().ok())
            .flatten()
            .filter(|value| *value > 0)
    };
    let trailing = number(&raw[last + 1..])?;
    if seed.is_file() {
        return None;
    }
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
}
