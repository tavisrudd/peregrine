//! Typed picker acceptance and lossless result encoding, prepared on a worker.

use crate::selection::{Candidate, Target};
use crate::worker::WorkerPermit;
use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub(crate) mod protocol;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Format {
    Text,
    Jsonl,
    Paths0,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Types(u8);
impl Types {
    pub(crate) const FILE: Self = Self(1);
    pub(crate) const DIRECTORY: Self = Self(2);
    pub(crate) const LOCATION: Self = Self(4);
    pub(crate) const DEFAULT: Self = Self(1 | 2 | 4);
    pub(crate) const PATHS: Self = Self(1 | 2);

    pub(crate) fn insert(&mut self, other: Self) {
        self.0 |= other.0;
    }
    pub(crate) fn contains(self, other: Self) -> bool {
        self.0 & other.0 != 0
    }
    pub(crate) fn permits(self, target: &Target) -> bool {
        match target {
            Target::File(_) => self.contains(Self::FILE),
            Target::Directory(_) => self.contains(Self::DIRECTORY),
            Target::Location { .. } => self.contains(Self::LOCATION),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Options {
    pub(crate) single: bool,
    pub(crate) format: Format,
    pub(crate) types: Types,
    pub(crate) invocation_cwd: PathBuf,
    pub(crate) initial_query: String,
    /// Raw shell token used only to seed a location-aware picker startup.
    pub(crate) resume: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PickResult {
    File {
        path: PathBuf,
    },
    Directory {
        path: PathBuf,
    },
    Location {
        path: PathBuf,
        byte: usize,
        line: usize,
        column: usize,
    },
}
impl PickResult {
    pub(crate) fn path(&self) -> &Path {
        match self {
            Self::File { path } | Self::Directory { path } | Self::Location { path, .. } => path,
        }
    }
}

#[derive(Debug)]
pub(crate) struct Accepted {
    pub(crate) results: Vec<PickResult>,
    /// Complete, preflighted records. Only the CLI writes them, after UI cleanup.
    pub(crate) bytes: Vec<u8>,
}

#[derive(Debug)]
pub(crate) enum Outcome {
    Accepted(Accepted),
    Cancelled,
}

/// Validate all members before producing any output. Group by raw lookup spelling,
/// never Path component equality, which would merge distinct symlink/.. lookups.
pub(crate) fn validate_and_encode(
    candidates: &[Arc<Candidate>],
    options: &Options,
    permit: &WorkerPermit,
) -> Result<Accepted, String> {
    if candidates.is_empty() {
        return Err("No selectable result".to_owned());
    }
    let mut groups: HashMap<OsString, Vec<usize>> = HashMap::new();
    let mut paths = Vec::with_capacity(candidates.len());
    for (index, candidate) in candidates.iter().enumerate() {
        permit.check()?;
        if !options.types.permits(&candidate.target) {
            return Err("Result type is excluded by --types".to_owned());
        }
        if options.format == Format::Paths0 && matches!(candidate.target, Target::Location { .. }) {
            return Err(
                "paths0 accepts paths only; use M-RET to collect the containing file".to_owned(),
            );
        }
        let path = candidate.target.path();
        let path = if path.is_absolute() {
            path.to_owned()
        } else {
            options.invocation_cwd.join(path)
        };
        groups
            .entry(path.as_os_str().to_owned())
            .or_default()
            .push(index);
        paths.push(path);
    }
    let mut results = vec![None; candidates.len()];
    let mut remaining_bytes = 64 * 1024 * 1024;
    for indexes in groups.values() {
        permit.check()?;
        let path = &paths[indexes[0]];
        let has_locations = indexes
            .iter()
            .any(|index| matches!(candidates[*index].target, Target::Location { .. }));
        if has_locations
            && indexes
                .iter()
                .any(|index| matches!(candidates[*index].target, Target::Directory(_)))
        {
            return Err(member_error(path, "target type changed since search"));
        }
        let resource = if has_locations {
            let resource = crate::loading::read_file_snapshot_bounded(
                path,
                permit,
                remaining_bytes.min(4 * 1024 * 1024),
            )
            .map_err(|error| member_error(path, &error.to_string()))?;
            remaining_bytes -= resource.bytes.len();
            Some(resource)
        } else {
            let metadata =
                std::fs::metadata(path).map_err(|error| member_error(path, &error.to_string()))?;
            let valid = indexes.iter().all(|index| match candidates[*index].target {
                Target::File(_) => metadata.is_file(),
                Target::Directory(_) => metadata.is_dir(),
                Target::Location { .. } => false,
            });
            if !valid {
                return Err(member_error(path, "target type changed since search"));
            }
            None
        };
        for index in indexes {
            permit.check()?;
            let path = paths[*index].clone();
            let result = match &candidates[*index].target {
                Target::File(_) => PickResult::File { path },
                Target::Directory(_) => PickResult::Directory { path },
                Target::Location { hint, .. } => {
                    let resource = resource.as_ref().expect("location group has a snapshot");
                    if resource.file_stamp.as_ref() != Some(&hint.stamp) {
                        return Err(member_error(
                            &path,
                            "file changed since search; remove the selection and refresh",
                        ));
                    }
                    crate::position::LiteralPosition::new(
                        resource,
                        hint.byte,
                        crate::document::Affinity::Before,
                    )
                    .ok_or_else(|| {
                        member_error(&path, "search position is outside the UTF-8 text")
                    })?;
                    let (line, column) = resource.line_column(hint.byte).ok_or_else(|| {
                        member_error(&path, "search position has no physical coordinates")
                    })?;
                    PickResult::Location {
                        path,
                        byte: hint.byte,
                        line,
                        column,
                    }
                }
            };
            results[*index] = Some(result);
        }
    }
    permit.check()?;
    let results: Vec<_> = results
        .into_iter()
        .map(|result| result.expect("every group was validated"))
        .collect();
    let bytes = encode(&results, options.format, &options.invocation_cwd)?;
    permit.check()?;
    Ok(Accepted { results, bytes })
}

fn member_error(path: &Path, message: &str) -> String {
    let name = path.file_name().unwrap_or(path.as_os_str());
    let label = ov_text::sanitize_label_owned(name.to_string_lossy().into_owned());
    let message = ov_text::sanitize_label_owned(message.to_owned());
    format!("{message}: {label}")
}

/// Encode the complete accepted set in memory. A later member cannot fail after
/// an earlier record has reached stdout.
pub(crate) fn encode(
    results: &[PickResult],
    format: Format,
    invocation_cwd: &Path,
) -> Result<Vec<u8>, String> {
    let mut output = Vec::new();
    for result in results {
        let path = result.path();
        match format {
            Format::Text => {
                let path = path.to_str().ok_or_else(|| {
                    "text output requires UTF-8 paths; use jsonl or paths0".to_owned()
                })?;
                if path.chars().any(char::is_control) {
                    return Err(
                        "text output rejects path control characters; use jsonl or paths0"
                            .to_owned(),
                    );
                }
                // Strip bytes rather than Path components, retaining exact spelling.
                let relative = invocation_cwd
                    .to_str()
                    .and_then(|cwd| {
                        let prefix = cwd.trim_end_matches('/');
                        path.strip_prefix(prefix)
                            .and_then(|suffix| suffix.strip_prefix('/'))
                            .filter(|suffix| !suffix.is_empty())
                    })
                    .unwrap_or(path);
                output.extend_from_slice(relative.as_bytes());
                if let PickResult::Location { line, column, .. } = result {
                    output.extend_from_slice(format!(":{line}:{column}").as_bytes());
                }
                output.push(b'\n');
            }
            Format::Jsonl => {
                let mut record = serde_json::json!({
                    "version": 1,
                    "kind": match result { PickResult::File { .. } => "file", PickResult::Directory { .. } => "directory", PickResult::Location { .. } => "location" },
                    "path_bytes_base64": String::from_utf8(crate::tui::encode_base64(path.as_os_str().as_encoded_bytes())).expect("base64 is ASCII"),
                });
                if let Some(path) = path.to_str() {
                    record["path"] = path.into();
                }
                if let PickResult::Location {
                    byte, line, column, ..
                } = result
                {
                    record["byte"] = (*byte).into();
                    record["line"] = (*line).into();
                    record["column"] = (*column).into();
                    record["column_unit"] = "unicode-scalar".into();
                }
                serde_json::to_writer(&mut output, &record).map_err(|error| error.to_string())?;
                output.push(b'\n');
            }
            Format::Paths0 => {
                if matches!(result, PickResult::Location { .. }) {
                    return Err("paths0 accepts path results only".to_owned());
                }
                output.extend_from_slice(path.as_os_str().as_encoded_bytes());
                output.push(0);
            }
        }
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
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
        let fixture =
            crate::test_fixtures::FixtureDir::new(&[("a", "α\té\r\nsecond\n".as_bytes())]);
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
        assert!(matches!(
            accepted.results[0],
            PickResult::Location {
                byte: 3,
                line: 1,
                column: 3,
                ..
            }
        ));
    }
    #[test]
    fn rejects_stale_missing_and_interior_utf8_without_records() {
        let fixture =
            crate::test_fixtures::FixtureDir::new(&[("a", "α".as_bytes()), ("b", b"old")]);
        let a = fixture.path().join("a");
        let b = fixture.path().join("b");
        let opts = options(fixture.path(), Format::Jsonl);
        let permit = WorkerPermit::for_test();
        assert!(validate_and_encode(&[location(&a, 1)], &opts, &permit).is_err());
        let stale = location(&b, 0);
        std::fs::write(&b, b"changed").unwrap();
        assert!(
            validate_and_encode(&[candidate(Target::File(a.clone())), stale], &opts, &permit)
                .is_err()
        );
        std::fs::remove_file(&a).unwrap();
        assert!(validate_and_encode(&[candidate(Target::File(a))], &opts, &permit).is_err());
        assert!(validate_and_encode(
            &[candidate(Target::File(fixture.path().to_owned()))],
            &opts,
            &permit
        )
        .is_err());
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
        assert!(encode(
            &[results[0].clone(), location],
            Format::Paths0,
            Path::new("/root")
        )
        .is_err());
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
        assert!(validate_and_encode(
            &members,
            &options(fixture.path(), Format::Jsonl),
            &WorkerPermit::for_test()
        )
        .is_ok());
        opts.types = Types::FILE;
        opts.types.insert(Types::LOCATION);
        assert!(validate_and_encode(&members, &opts, &WorkerPermit::for_test()).is_err());
        opts.types = Types::DIRECTORY;
        assert!(validate_and_encode(&members, &opts, &WorkerPermit::for_test()).is_err());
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
        assert!(validate_and_encode(
            std::slice::from_ref(&chosen),
            &options(fixture.path(), Format::Jsonl),
            &WorkerPermit::for_test(),
        )
        .is_err());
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
}
