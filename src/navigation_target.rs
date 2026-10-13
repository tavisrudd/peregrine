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

pub(crate) fn parse_jump(input: &str) -> Result<JumpTarget, String> {
    let input = input.trim();
    if input.is_empty() {
        return Err("--jump needs a line, Org ID, or heading".to_owned());
    }
    if input.starts_with("<<") && input.ends_with(">>") {
        return (input.len() > 4)
            .then(|| JumpTarget::Anchor(input[2..input.len() - 2].to_owned()))
            .ok_or_else(|| "--jump <<anchor>> needs a name".to_owned());
    }
    if let Some(line) = input.strip_prefix("line:") {
        return line
            .trim()
            .parse::<usize>()
            .ok()
            .filter(|line| *line > 0)
            .map(JumpTarget::Line)
            .ok_or_else(|| "--jump line: needs a positive raw line number".to_owned());
    }
    if let Some(id) = input.strip_prefix("id:") {
        let id = id.trim();
        return (!id.is_empty())
            .then(|| JumpTarget::Id(id.to_owned()))
            .ok_or_else(|| "--jump id: needs an Org ID".to_owned());
    }
    if let Some(heading) = input.strip_prefix("heading:") {
        let heading = heading.trim();
        return (!heading.is_empty())
            .then(|| JumpTarget::Heading(heading.to_owned()))
            .ok_or_else(|| "--jump heading: needs text".to_owned());
    }
    if let Ok(line) = input.parse::<usize>() {
        return (line > 0)
            .then_some(JumpTarget::Line(line))
            .ok_or_else(|| "--jump needs a positive raw line number".to_owned());
    }
    if input.starts_with("org:") {
        return (input.len() > 4)
            .then(|| JumpTarget::Id(input.to_owned()))
            .ok_or_else(|| "--jump needs an Org ID after org:".to_owned());
    }
    Ok(JumpTarget::Heading(input.to_owned()))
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
