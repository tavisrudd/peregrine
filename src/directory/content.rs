//! Scoped, cancellable content predicates and bounded display facts.
//!
//! The shared pattern compiler owns query meaning. Ripgrep only discovers paths
//! and supplies a conservative prefilter; coherent snapshots are the final
//! authority. Results retain stamps and coordinate hints, never file contents.
use super::Policy;
use crate::{
    resource::FileStamp,
    search_pattern::{syntax::Query, Orderless, QueryOptions},
    worker::{Ended, WorkerPermit},
};
use std::{
    collections::HashSet,
    ffi::OsStr,
    ops::Range,
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

const PROCESS_LIMIT: Duration = Duration::from_secs(10);
const BATCH_BYTES: usize = 32 * 1024;
const BATCH_FILES: usize = 128;
const EXTRACT_CHARS: usize = 240;
pub(crate) use crate::search_pattern::syntax::MatchScope as ContentScope;

#[derive(Clone, Copy)]
struct Limits {
    listing_bytes: usize,
    files: usize,
    file_bytes: usize,
    verified_bytes: usize,
    matches: usize,
    result_bytes: usize,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            listing_bytes: 8 * 1024 * 1024,
            files: 50_000,
            file_bytes: 4 * 1024 * 1024,
            verified_bytes: 64 * 1024 * 1024,
            matches: 5_000,
            result_bytes: 4 * 1024 * 1024,
        }
    }
}

/// Coordinates are hints until verified against the resource loaded for preview.
#[derive(Clone, Debug)]
pub(crate) struct ContentMatch {
    pub(crate) path: PathBuf,
    pub(crate) stamp: FileStamp,
    pub(crate) byte: usize,
    pub(crate) line: usize,
    pub(crate) column: usize,
    pub(crate) extract: String,
    pub(crate) extract_highlights: Vec<(usize, usize)>,
}

#[derive(Debug, Default)]
pub(crate) struct ContentFacts {
    pub(crate) matches: Vec<ContentMatch>,
    pub(crate) partial: bool,
    pub(crate) skipped_files: usize,
}

pub(crate) fn search(
    root: &Path,
    policy: Policy,
    file_query: &Query,
    content_query: &Query,
    scope: ContentScope,
    permit: &WorkerPermit,
) -> Result<ContentFacts, String> {
    search_with_limits(
        root,
        policy,
        file_query,
        content_query,
        scope,
        permit,
        Limits::default(),
    )
}

fn search_with_limits(
    root: &Path,
    policy: Policy,
    file_query: &Query,
    content_query: &Query,
    scope: ContentScope,
    permit: &WorkerPermit,
    limits: Limits,
) -> Result<ContentFacts, String> {
    permit.check()?;
    let files = Orderless::from_query(file_query, QueryOptions::PATH);
    let contents = Orderless::from_query(content_query, QueryOptions::default());
    for matcher in [&files, &contents] {
        if !matcher.errors().is_empty() {
            return Err(matcher.errors().join("; "));
        }
    }
    let mut command = crate::paths::file_listing_command(root, policy.no_ignore, policy.hidden);
    let (output, mut partial) = bounded_output(&mut command, limits.listing_bytes, permit)?;
    let (mut paths, limited) = listing_paths(&output, &files, limits.files, permit)?;
    partial |= limited;
    paths.sort();
    paths.dedup();
    let mut skipped_files = 0;
    let mut eligible_paths = Vec::with_capacity(paths.len());
    for path in paths {
        permit.check()?;
        match std::fs::metadata(root.join(&path)) {
            Ok(metadata) if metadata.is_file() && metadata.len() <= limits.file_bytes as u64 => {
                eligible_paths.push(path);
            }
            _ => {
                partial = true;
                skipped_files += 1;
            }
        }
    }
    let mut paths = eligible_paths;
    if paths.is_empty() {
        return Ok(ContentFacts {
            partial,
            skipped_files,
            ..Default::default()
        });
    }
    // This compiler-owned pattern is only a superset. AND, negation, fuzzy
    // semantics and case remain the selected scope's predicate responsibility.
    if let Some(pattern) = contents.rg_prefilter() {
        let (eligible, limited) = prefilter(root, &paths, &pattern, limits.listing_bytes, permit)?;
        paths.retain(|path| eligible.contains(path));
        partial |= limited;
    }
    let mut result = verify_paths(root, &paths, &contents, scope, permit, limits)?;
    result.partial |= partial;
    result.skipped_files += skipped_files;
    Ok(result)
}

fn listing_paths(
    output: &[u8],
    files: &Orderless,
    maximum: usize,
    permit: &WorkerPermit,
) -> Result<(Vec<PathBuf>, bool), String> {
    let mut partial = false;
    let mut paths = Vec::new();
    for (listed, record) in output.split_inclusive(|byte| *byte == 0).enumerate() {
        permit.check()?;
        // A stopped process may leave its final NUL record incomplete.
        if record.last() != Some(&0) || listed == maximum {
            partial = true;
            break;
        }
        let raw = &record[..record.len() - 1];
        if raw.is_empty() {
            continue;
        }
        let label =
            crate::input_safety::sanitize_label_owned(String::from_utf8_lossy(raw).into_owned());
        if files.matches(&label) {
            paths.push(PathBuf::from(std::ffi::OsString::from_vec(raw.to_vec())));
        }
    }
    Ok((paths, partial))
}

fn verify_paths(
    root: &Path,
    paths: &[PathBuf],
    contents: &Orderless,
    scope: ContentScope,
    permit: &WorkerPermit,
    limits: Limits,
) -> Result<ContentFacts, String> {
    let mut result = ContentFacts::default();
    let mut verified = 0usize;
    let mut retained = 0usize;
    for relative in paths {
        permit.check()?;
        if result.matches.len() == limits.matches || verified >= limits.verified_bytes {
            result.partial = true;
            break;
        }
        let path = root.join(relative);
        // A failed bounded read may consume its complete allowance plus the
        // one-byte overflow probe. Reserve that probe before starting the read.
        let budget = limits
            .file_bytes
            .min((limits.verified_bytes - verified).saturating_sub(1));
        let resource = match crate::loading::read_file_snapshot_bounded(&path, permit, budget) {
            Ok(resource) => resource,
            Err(_) => {
                permit.check()?;
                result.partial = true;
                result.skipped_files += 1;
                verified = verified.saturating_add(budget + 1);
                continue;
            }
        };
        verified += resource.bytes.len();
        if crate::input_safety::looks_binary(&resource.bytes)
            || resource
                .bytes
                .chunks(64 * 1024)
                .try_fold(false, |found, chunk| {
                    permit.check().map(|_| found || chunk.contains(&0))
                })?
        {
            continue;
        }
        let text = match resource.text() {
            Ok(text) => text,
            Err(_) => {
                result.partial = true;
                result.skipped_files += 1;
                continue;
            }
        };
        let Some(byte) = first_match(text, contents, scope, permit)? else {
            continue;
        };
        permit.check()?;
        let (line, column) = resource
            .line_column(byte)
            .expect("compiler returns a source boundary");
        let excerpt = extract(text, byte);
        let mut extract_highlights = Vec::new();
        // Match against the complete original matching unit; clipping must not
        // change anchors or turn artificial excerpt edges into word boundaries.
        if excerpt.highlights_safe {
            let base = if scope == ContentScope::Line {
                excerpt.line_start
            } else {
                0
            };
            let candidate = if scope == ContentScope::Line {
                &text[base..excerpt.line_end]
            } else {
                text
            };
            let start = text[base..excerpt.window.start].chars().count();
            let stop = start + text[excerpt.window.clone()].chars().count();
            contents.ranges_clipped_into(candidate, start..stop, &mut extract_highlights);
            if excerpt.leading_marker {
                for span in &mut extract_highlights {
                    span.0 += 1;
                    span.1 += 1;
                }
            }
        }
        let extract = excerpt.display;
        let size = path.as_os_str().len()
            + extract.len()
            + extract_highlights.len() * std::mem::size_of::<(usize, usize)>()
            + std::mem::size_of::<ContentMatch>();
        if retained.saturating_add(size) > limits.result_bytes {
            result.partial = true;
            break;
        }
        retained += size;
        result.matches.push(ContentMatch {
            path,
            stamp: resource
                .file_stamp
                .clone()
                .expect("disk snapshot has a stamp"),
            byte,
            line,
            column,
            extract,
            extract_highlights,
        });
    }
    permit.check()?;
    Ok(result)
}

fn first_match(
    text: &str,
    matcher: &Orderless,
    scope: ContentScope,
    permit: &WorkerPermit,
) -> Result<Option<usize>, String> {
    if scope == ContentScope::File {
        return Ok(matcher
            .matches(text)
            .then(|| matcher.first_positive_byte(text).unwrap_or(0)));
    }
    let mut offset = 0;
    // An empty file has no lines. A newline denotes an actual empty line; the
    // trailing terminator does not manufacture an additional candidate.
    for raw in text.split_inclusive('\n') {
        permit.check()?;
        let line = if let Some(line) = raw.strip_suffix('\n') {
            line.strip_suffix('\r').unwrap_or(line)
        } else {
            raw
        };
        if matcher.matches(line) {
            return Ok(Some(
                offset + matcher.first_positive_byte(line).unwrap_or(0),
            ));
        }
        offset += raw.len();
    }
    Ok(None)
}

fn bounded_output(
    command: &mut Command,
    maximum: usize,
    permit: &WorkerPermit,
) -> Result<(Vec<u8>, bool), String> {
    let output = permit
        .run_bounded(command, PROCESS_LIMIT, maximum, 16 * 1024)
        .map_err(|error| format!("Content search: {error}"))?;
    permit.check()?;
    let partial = output.ended == Ended::Stopped || output.stdout.len() > maximum;
    if output.ended == Ended::TimedOut {
        return Err("Content search: ripgrep timed out".to_owned());
    }
    if !partial && !matches!(output.code(), Some(0 | 1)) {
        return Err(format!(
            "Content search: {}",
            crate::input_safety::sanitize_label_owned(
                String::from_utf8_lossy(&output.stderr).trim().to_owned()
            )
        ));
    }
    let mut bytes = output.stdout;
    bytes.truncate(maximum);
    Ok((bytes, partial))
}

fn prefilter(
    root: &Path,
    paths: &[PathBuf],
    pattern: &str,
    maximum: usize,
    permit: &WorkerPermit,
) -> Result<(HashSet<PathBuf>, bool), String> {
    let mut eligible = HashSet::new();
    let mut partial = false;
    let mut cursor = 0;
    let mut remaining = maximum;
    while cursor < paths.len() {
        permit.check()?;
        let start = cursor;
        let mut bytes = 0;
        while cursor < paths.len() && cursor - start < BATCH_FILES {
            let size = paths[cursor].as_os_str().len() + 1;
            if cursor > start && bytes + size > BATCH_BYTES {
                break;
            }
            bytes += size;
            cursor += 1;
        }
        let mut command = Command::new("rg");
        command
            .current_dir(root)
            .args([
                "--no-config",
                "--no-mmap",
                "--files-with-matches",
                "--null",
                "--multiline",
                "--regexp",
                pattern,
                "--",
            ])
            .args(&paths[start..cursor]);
        let (output, limited) = bounded_output(&mut command, remaining, permit)?;
        remaining = remaining.saturating_sub(output.len());
        partial |= limited;
        for record in output.split_inclusive(|byte| *byte == 0) {
            if record.last() != Some(&0) {
                break;
            }
            let raw = &record[..record.len() - 1];
            if raw.is_empty() {
                continue;
            }
            eligible.insert(PathBuf::from(OsStr::from_bytes(raw)));
        }
        if remaining == 0 || limited {
            partial = true;
            break;
        }
    }
    Ok((eligible, partial))
}

struct Extract {
    display: String,
    window: Range<usize>,
    line_start: usize,
    line_end: usize,
    leading_marker: bool,
    highlights_safe: bool,
}

fn extract(text: &str, byte: usize) -> Extract {
    let start = text[..byte].rfind('\n').map_or(0, |at| at + 1);
    let end = text[byte..].find('\n').map_or(text.len(), |at| byte + at);
    let line = &text[start..end];
    let line = if end < text.len() {
        line.strip_suffix('\r').unwrap_or(line)
    } else {
        line
    };
    let point = text[start..byte].chars().count();
    let skip = point.saturating_sub(EXTRACT_CHARS / 3);
    let window_start = line
        .char_indices()
        .nth(skip)
        .map_or(line.len(), |(at, _)| at);
    let window_end = line[window_start..]
        .char_indices()
        .nth(EXTRACT_CHARS)
        .map_or(line.len(), |(at, _)| window_start + at);
    let raw = &line[window_start..window_end];
    let sanitized = crate::input_safety::sanitize_label(raw);
    let highlights_safe = matches!(sanitized, std::borrow::Cow::Borrowed(_));
    let mut snippet = String::new();
    if skip != 0 {
        snippet.push('…');
    }
    snippet.push_str(&sanitized);
    if window_end != line.len() {
        snippet.push('…');
    }
    Extract {
        display: snippet,
        window: start + window_start..start + window_end,
        line_start: start,
        line_end: start + line.len(),
        leading_marker: skip != 0,
        highlights_safe,
    }
}

#[cfg(test)]
mod tests;
