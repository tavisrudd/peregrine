//! Initial navigation intents shared by CLI routing and window adapters.
//! The unresolved target grants no position authority; a loading worker
//! resolves source coordinates against its immutable resource.

use crate::position::{Affinity, LiteralPosition, Origin, Snapshot};
use crate::worker::WorkerPermit;
use crate::{
    document::prepared_text::{PreparedPosition, PreparedRevision},
    resource::ResourceData,
};
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
pub(crate) enum InitialTarget {
    Jump(JumpTarget),
    Search(String),
    Source { line: usize, column: usize },
}

/// A physical source point resolved against the immutable resource being opened.
#[derive(Clone)]
pub(crate) struct ResolvedSource {
    pub(crate) exact: LiteralPosition,
    pub(crate) line: usize,
    pub(crate) column: usize,
    pub(crate) prepared: Option<PreparedPosition>,
}

impl ResolvedSource {
    pub(crate) fn at(
        resource: &Arc<ResourceData>,
        line: usize,
        column: usize,
        permit: &WorkerPermit,
    ) -> Result<Option<Self>, String> {
        let Some((byte, line, column)) = resource.checked_line_column(line, column, permit)? else {
            return Ok(None);
        };
        Ok(
            LiteralPosition::new(resource, byte, Affinity::Before).map(|exact| Self {
                exact,
                line,
                column,
                prepared: None,
            }),
        )
    }

    pub(crate) fn in_document(
        revision: &PreparedRevision,
        resource: &Arc<ResourceData>,
        path: &Path,
        line: usize,
        column: usize,
        permit: &WorkerPermit,
    ) -> Result<Option<Self>, String> {
        let mut source = match Self::at(resource, line, column, permit)? {
            Some(source) => source,
            None => return Ok(None),
        };
        let origin = Origin {
            source: Arc::new(Snapshot {
                path: path.to_owned(),
                resource: resource.clone(),
            }),
            offset: source.exact.byte(),
        };
        let rebased = revision.origins().rebase(&origin, permit)?.or_else(|| {
            revision
                .origins()
                .end_position(revision.body_range().end)
                .filter(|end| {
                    end.offset == origin.offset
                        && Arc::ptr_eq(&end.source.resource, &origin.source.resource)
                })
                .map(|_| revision.body_range().end)
        });
        source.prepared = rebased.and_then(|byte| revision.position(byte, Affinity::Before));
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
    if let Some(anchor) = input
        .strip_prefix("<<")
        .and_then(|rest| rest.strip_suffix(">>"))
    {
        return (!anchor.is_empty())
            .then(|| JumpTarget::Anchor(anchor.to_owned()))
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
    pub(crate) path: PathBuf,
    pub(crate) line: usize,
    pub(crate) column: usize,
}

/// An existing literal filename always wins over numeric suffix syntax.
/// A missing or incomplete seed is ordinary picker query text.
pub(crate) fn path_location(seed: &Path) -> Option<PathLocation> {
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
    let prefix = Path::new(OsStr::from_bytes(&raw[..last]));
    if prefix.is_file() {
        return Some(PathLocation {
            path: prefix.to_owned(),
            line: trailing,
            column: 1,
        });
    }
    let middle = raw[..last].iter().rposition(|byte| *byte == b':')?;
    let line = number(&raw[middle + 1..last])?;
    let path = Path::new(OsStr::from_bytes(&raw[..middle]));
    path.is_file().then(|| PathLocation {
        path: path.to_owned(),
        line,
        column: trailing,
    })
}

#[cfg(test)]
mod tests;
