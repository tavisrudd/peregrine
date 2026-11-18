//! Typed picker acceptance and lossless result encoding, prepared on a worker.

use crate::selection::{Candidate, Target};
use crate::worker::WorkerPermit;
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Format {
    Text,
    Jsonl,
    Paths0,
}
impl Format {
    /// The result types a pick returns when `--types` is not given: paths
    /// only for `paths0`, which cannot encode locations, else every kind.
    pub(crate) fn default_types(self) -> Types {
        match self {
            Self::Paths0 => Types::PATHS,
            Self::Text | Self::Jsonl => Types::DEFAULT,
        }
    }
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
    #[cfg(test)]
    pub(crate) fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
    pub(crate) fn contains(self, other: Self) -> bool {
        self.0 & other.0 != 0
    }
    /// The kinds of entries a picker starts by listing: directories alone
    /// when only directories can be returned, files when directories cannot,
    /// else both.
    pub(crate) fn entry_kinds(self) -> crate::directory::EntryKinds {
        use crate::directory::EntryKinds;
        match (
            self.contains(Self::DIRECTORY),
            self.contains(Self::FILE) || self.contains(Self::LOCATION),
        ) {
            (true, false) => EntryKinds::Directories,
            (false, true) => EntryKinds::Files,
            _ => EntryKinds::Mixed,
        }
    }
    pub(crate) fn permits(self, target: &Target) -> bool {
        match target {
            Target::File(_) => self.contains(Self::FILE),
            Target::Directory(_) => self.contains(Self::DIRECTORY),
            Target::Location { .. } => self.contains(Self::LOCATION),
        }
    }
    /// The form of `candidate` this policy returns: itself when permitted,
    /// else the containing directory of an excluded file or location when
    /// directories are permitted and files are not, else none. With files
    /// permitted, a location's containing file is collected explicitly
    /// (`M-RET`), never substituted.
    pub(crate) fn admit(self, candidate: &Arc<Candidate>) -> Option<Arc<Candidate>> {
        if self.permits(&candidate.target) {
            return Some(candidate.clone());
        }
        if matches!(candidate.target, Target::Directory(_))
            || !self.contains(Self::DIRECTORY)
            || self.contains(Self::FILE)
        {
            return None;
        }
        let parent = candidate
            .target
            .path()
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())?;
        Some(crate::directory::directory_candidate_for(
            parent.to_owned(),
            parent.display().to_string(),
        ))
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

impl Options {
    /// The listing modeline's lighter: `Pick`, followed by the `--types`
    /// policy as the command line spells it when it is not the format's
    /// default (`Pick: directory`).
    pub(crate) fn lighter(&self) -> String {
        if self.types == self.format.default_types() {
            return "Pick".to_owned();
        }
        let names = [
            (Types::FILE, "file"),
            (Types::DIRECTORY, "directory"),
            (Types::LOCATION, "location"),
        ]
        .into_iter()
        .filter(|(kind, _)| self.types.contains(*kind))
        .map(|(_, name)| name)
        .collect::<Vec<_>>();
        format!("Pick: {}", names.join(","))
    }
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
    // Excluded files and locations become their directory; several in one
    // directory, or one beside that directory itself, return it once.
    let mut admitted: Vec<Arc<Candidate>> = Vec::with_capacity(candidates.len());
    let mut seen = HashSet::with_capacity(candidates.len());
    for candidate in candidates {
        permit.check()?;
        let candidate = options.types.admit(candidate).ok_or_else(|| {
            let kind = match candidate.target {
                Target::File(_) => "File",
                Target::Directory(_) => "Directory",
                Target::Location { .. } => "Location",
            };
            format!("{kind} results are excluded by --types")
        })?;
        if seen.insert(candidate.target.clone()) {
            admitted.push(candidate);
        }
    }
    let candidates = admitted.as_slice();
    let mut groups: HashMap<OsString, Vec<usize>> = HashMap::new();
    let mut paths = Vec::with_capacity(candidates.len());
    for (index, candidate) in candidates.iter().enumerate() {
        permit.check()?;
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
    let label = pere_text::sanitize_label_owned(name.to_string_lossy().into_owned());
    let message = pere_text::sanitize_label_owned(message.to_owned());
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
mod tests;
