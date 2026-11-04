//! Scoped, cancellable content predicates and bounded display facts.
//!
//! The shared pattern compiler owns query meaning. Ripgrep only discovers paths
//! and supplies a conservative prefilter; coherent snapshots are the final
//! authority. Results retain stamps and coordinate hints, never file contents.
use super::Policy;
use crate::platform::ffi::{OsStrExt, OsStringExt};
use crate::{
    resource::FileStamp,
    search_pattern::{syntax::Query, Orderless, QueryOptions},
    worker::{Ended, WorkerPermit},
};
use std::{
    collections::{BTreeMap, HashSet},
    ffi::OsStr,
    ops::Range,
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
    occurrences: bool,
    occurrence_limit: usize,
    span_limit: usize,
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
            occurrences: false,
            occurrence_limit: 10_000,
            span_limit: 100_000,
            result_bytes: 4 * 1024 * 1024,
        }
    }
}

/// Coordinates are hints until verified against the resource loaded for preview.
#[derive(Clone, Debug)]
pub(crate) struct ContentMatch {
    pub(crate) path: PathBuf,
    pub(crate) stamp: FileStamp,
    pub(crate) file_level: bool,
    pub(crate) byte: usize,
    pub(crate) line: usize,
    pub(crate) extract: String,
    pub(crate) extract_highlights: Vec<(usize, usize)>,
}

/// The bounded raw listing, independent of any character query.
pub(crate) struct Listing {
    output: Vec<u8>,
    partial: bool,
}

pub(crate) fn listing(
    root: &Path,
    policy: Policy,
    permit: &WorkerPermit,
) -> Result<Listing, String> {
    listing_with_limit(root, policy, Limits::default().listing_bytes, permit)
}

fn listing_with_limit(
    root: &Path,
    policy: Policy,
    limit: usize,
    permit: &WorkerPermit,
) -> Result<Listing, String> {
    permit.check()?;
    let mut command = crate::paths::file_listing_command(root, policy.no_ignore, policy.hidden);
    let (output, partial) = bounded_output(&mut command, limit, permit)?;
    Ok(Listing { output, partial })
}

#[derive(Debug, Default)]
pub(crate) struct ContentFacts {
    pub(crate) matches: Vec<ContentMatch>,
    pub(crate) partial: bool,
    pub(crate) skipped_files: usize,
    /// Listed paths, relative to the root, skipped before reading because
    /// they are not regular files or exceed the per-file byte bound.
    pub(crate) skipped: Vec<PathBuf>,
    /// No bound was reached, no read failed, and the whole listed domain fits
    /// the verified byte bound. A refining query over the same listing then
    /// matches only files among these, and its fresh scan skips only files in
    /// `skipped` and reaches no bound this one did not, so searching these
    /// matches and skipped paths alone gives the fresh result.
    pub(crate) refinable: bool,
    /// Listed files, after the file query and size checks, that the prefilter
    /// and verification searched.
    #[cfg(test)]
    pub(crate) domain_files: usize,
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

pub(crate) fn search_occurrences(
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
        Limits {
            occurrences: true,
            ..Limits::default()
        },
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
    search_listing(
        root,
        ListingInput::Fresh(policy),
        file_query,
        content_query,
        scope,
        permit,
        limits,
    )
}

pub(crate) fn search_retained(
    root: &Path,
    listing: &Listing,
    file_query: &Query,
    content_query: &Query,
    scope: ContentScope,
    occurrences: bool,
    permit: &WorkerPermit,
) -> Result<ContentFacts, String> {
    search_listing(
        root,
        ListingInput::Retained(listing),
        file_query,
        content_query,
        scope,
        permit,
        Limits {
            occurrences,
            ..Limits::default()
        },
    )
}

/// A query that refines the one which produced `previous` over `listing`
/// searches only that result's matched and skipped paths, relative to the
/// root. The caller proves the refinement (file and content queries, same
/// scope and occurrence mode) and that the previous result was
/// [`ContentFacts::refinable`] over this listing.
#[allow(clippy::too_many_arguments)] // Each input is one independent search fact.
pub(crate) fn search_refined(
    root: &Path,
    listing: &Listing,
    paths: Vec<PathBuf>,
    file_query: &Query,
    content_query: &Query,
    scope: ContentScope,
    occurrences: bool,
    permit: &WorkerPermit,
) -> Result<ContentFacts, String> {
    search_listing(
        root,
        ListingInput::Refined(listing, paths),
        file_query,
        content_query,
        scope,
        permit,
        Limits {
            occurrences,
            ..Limits::default()
        },
    )
}

enum ListingInput<'a> {
    Fresh(Policy),
    Retained(&'a Listing),
    Refined(&'a Listing, Vec<PathBuf>),
}

fn search_listing(
    root: &Path,
    listing: ListingInput<'_>,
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
    let fresh;
    let (listing, previous) = match listing {
        ListingInput::Fresh(policy) => {
            fresh = listing_with_limit(root, policy, limits.listing_bytes, permit)?;
            (&fresh, None)
        }
        ListingInput::Retained(listing) => (listing, None),
        ListingInput::Refined(listing, previous) => (listing, Some(previous)),
    };
    let refined = previous.is_some();
    let mut partial = listing.partial;
    let (mut paths, limited) = match previous {
        Some(mut previous) => {
            permit.check()?;
            previous.retain(|path| listed_path_matches(path.as_os_str().as_bytes(), &files));
            (previous, false)
        }
        None => listing_paths(&listing.output, &files, limits.files, permit)?,
    };
    partial |= limited;
    paths.sort();
    paths.dedup();
    let mut skipped = Vec::new();
    let mut domain_bytes = 0u64;
    let mut eligible_paths = Vec::with_capacity(paths.len());
    for path in paths {
        permit.check()?;
        match std::fs::metadata(root.join(&path)) {
            Ok(metadata) if metadata.is_file() && metadata.len() <= limits.file_bytes as u64 => {
                domain_bytes = domain_bytes.saturating_add(metadata.len());
                eligible_paths.push(path);
            }
            _ => {
                partial = true;
                skipped.push(path);
            }
        }
    }
    let mut paths = eligible_paths;
    #[cfg(test)]
    let domain_files = paths.len();
    // A refined domain inherits its base's proof that the whole listed domain
    // fits the verified byte bound; a fresh one measures it here. A listing
    // at its byte bound could let a prefilter's output reach that bound.
    // Skipped paths bound nothing: a refined search skips them again.
    let domain_fits = !listing.partial
        && !limited
        && listing.output.len() < limits.listing_bytes
        && (refined || domain_bytes < limits.verified_bytes as u64);
    if paths.is_empty() {
        return Ok(ContentFacts {
            partial,
            skipped_files: skipped.len(),
            skipped,
            refinable: domain_fits,
            #[cfg(test)]
            domain_files,
            ..Default::default()
        });
    }
    let mut prefilter_limited = false;
    // This compiler-owned pattern is only a superset. AND, negation, fuzzy
    // semantics and case remain the selected scope's predicate responsibility.
    if let Some(pattern) = contents.rg_prefilter() {
        let (eligible, limited) = prefilter(root, &paths, &pattern, limits.listing_bytes, permit)?;
        paths.retain(|path| eligible.contains(path));
        partial |= limited;
        prefilter_limited = limited;
    }
    let mut result = verify_paths(root, &paths, &contents, scope, permit, limits)?;
    // A read failure depends on which files the prefilter admits, so a
    // refined search could miss one a fresh search reports. A fresh refining
    // scan also stops after the match bound even when only non-matching
    // files follow, which a refined domain no longer holds.
    result.refinable = domain_fits
        && !prefilter_limited
        && !result.partial
        && result.skipped_files == 0
        && result.matches.chunk_by(|a, b| a.path == b.path).count() < limits.matches;
    result.partial |= partial;
    result.skipped_files += skipped.len();
    result.skipped = skipped;
    #[cfg(test)]
    {
        result.domain_files = domain_files;
    }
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
        if listed_path_matches(raw, files) {
            paths.push(PathBuf::from(std::ffi::OsString::from_vec(raw.to_vec())));
        }
    }
    Ok((paths, partial))
}

/// The file query's verdict on one listed relative path.
fn listed_path_matches(raw: &[u8], files: &Orderless) -> bool {
    files.matches(&pere_text::sanitize_label_owned(
        String::from_utf8_lossy(raw).into_owned(),
    ))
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
    let mut matching_files = 0usize;
    for relative in paths {
        permit.check()?;
        if matching_files >= limits.matches || verified >= limits.verified_bytes {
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
        if pere_text::looks_binary(&resource.bytes)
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
        if limits.occurrences {
            let mut occurrence_partial = false;
            let bytes = if scope == ContentScope::Line {
                line_occurrence_bytes(
                    text,
                    contents,
                    permit,
                    limits.occurrence_limit.saturating_sub(result.matches.len()),
                    &mut occurrence_partial,
                )?
            } else {
                file_occurrence_bytes(
                    text,
                    &resource.line_starts,
                    contents,
                    permit,
                    limits.occurrence_limit.saturating_sub(result.matches.len()),
                    limits.span_limit,
                    &mut occurrence_partial,
                )?
            };
            let mut file_matched = false;
            let mut retention_stopped = false;
            let paints = if scope == ContentScope::File && !bytes.is_empty() {
                Some(file_paints(
                    text,
                    contents,
                    permit,
                    limits.span_limit,
                    &mut occurrence_partial,
                )?)
            } else {
                None
            };
            let context = RetainContext {
                path: &path,
                resource: &resource,
                text,
                contents,
                scope,
                limits,
                permit,
                paints: paints.as_deref(),
            };
            for occurrence in bytes {
                if !retain_match(
                    &mut result,
                    &mut retained,
                    &context,
                    occurrence.byte,
                    occurrence.file_level,
                )? {
                    retention_stopped = true;
                    break;
                }
                file_matched = true;
            }
            matching_files += usize::from(file_matched);
            result.partial |= occurrence_partial;
            if occurrence_partial || retention_stopped {
                break;
            }
        } else if let Some(byte) = first_match(text, contents, scope, permit)? {
            let context = RetainContext {
                path: &path,
                resource: &resource,
                text,
                contents,
                scope,
                limits,
                permit,
                paints: None,
            };
            if !retain_match(&mut result, &mut retained, &context, byte, false)? {
                break;
            }
            matching_files += 1;
        }
    }
    permit.check()?;
    Ok(result)
}

struct RetainContext<'a> {
    path: &'a Path,
    resource: &'a crate::resource::ResourceData,
    text: &'a str,
    contents: &'a Orderless,
    scope: ContentScope,
    limits: Limits,
    permit: &'a WorkerPermit,
    paints: Option<&'a [Range<usize>]>,
}

#[derive(Debug)]
struct Occurrence {
    byte: usize,
    file_level: bool,
}

fn file_paints(
    text: &str,
    matcher: &Orderless,
    permit: &WorkerPermit,
    limit: usize,
    partial: &mut bool,
) -> Result<Vec<Range<usize>>, String> {
    permit.check()?;
    let mut spans = Vec::new();
    let mut emitted = 0;
    let mut cancelled = None;
    let complete = matcher.visit_positive_paints(text, |span| {
        if let Err(error) = permit.check() {
            cancelled = Some(error);
            return true;
        }
        if emitted >= limit {
            return true;
        }
        emitted += 1;
        if !span.is_empty() {
            spans.push(span);
        }
        false
    });
    if let Some(error) = cancelled {
        return Err(error);
    }
    *partial |= !complete;
    spans.sort_unstable_by_key(|span| (span.start, span.end));
    let mut written = 0;
    for read in 0..spans.len() {
        if read % 256 == 0 {
            permit.check()?;
        }
        let span = spans[read].clone();
        if written > 0 && spans[written - 1].end >= span.start {
            spans[written - 1].end = spans[written - 1].end.max(span.end);
        } else {
            spans[written] = span;
            written += 1;
        }
    }
    spans.truncate(written);
    Ok(spans)
}

fn retain_match(
    result: &mut ContentFacts,
    retained: &mut usize,
    context: &RetainContext<'_>,
    byte: usize,
    file_level: bool,
) -> Result<bool, String> {
    context.permit.check()?;
    if context.limits.occurrences && result.matches.len() >= context.limits.occurrence_limit {
        result.partial = true;
        return Ok(false);
    }
    let Some((line, _)) = context.resource.line_column(byte) else {
        return Err("Content search: match byte is outside its snapshot".to_owned());
    };
    let excerpt = extract(context.text, byte);
    let mut extract_highlights = Vec::new();
    // Match against the complete original matching unit; clipping must not
    // change anchors or turn artificial excerpt edges into word boundaries.
    if excerpt.highlights_safe {
        if let Some(paints) = context.paints {
            let window = &excerpt.window;
            let first = paints.partition_point(|span| span.end <= window.start);
            for span in paints[first..]
                .iter()
                .take_while(|span| span.start < window.end)
            {
                let start = span.start.max(window.start);
                let end = span.end.min(window.end);
                if start < end {
                    extract_highlights.push((
                        context.text[window.start..start].chars().count(),
                        context.text[window.start..end].chars().count(),
                    ));
                }
            }
        } else {
            let base = if context.scope == ContentScope::Line {
                excerpt.line_start
            } else {
                0
            };
            let candidate = if context.scope == ContentScope::Line {
                &context.text[base..excerpt.line_end]
            } else {
                context.text
            };
            let start = context.text[base..excerpt.window.start].chars().count();
            let stop = start + context.text[excerpt.window.clone()].chars().count();
            context
                .contents
                .ranges_clipped_into(candidate, start..stop, &mut extract_highlights);
        }
        if excerpt.leading_marker {
            for span in &mut extract_highlights {
                span.0 += 1;
                span.1 += 1;
            }
        }
    }
    let extract = excerpt.display;
    let size = context.path.as_os_str().len()
        + extract.len()
        + extract_highlights.len() * std::mem::size_of::<(usize, usize)>()
        + std::mem::size_of::<ContentMatch>();
    if retained.saturating_add(size) > context.limits.result_bytes {
        result.partial = true;
        return Ok(false);
    }
    *retained += size;
    result.matches.push(ContentMatch {
        path: context.path.to_owned(),
        file_level,
        stamp: context
            .resource
            .file_stamp
            .clone()
            .expect("disk snapshot has a stamp"),
        byte,
        line,
        extract,
        extract_highlights,
    });
    Ok(true)
}

fn line_occurrence_bytes(
    text: &str,
    matcher: &Orderless,
    permit: &WorkerPermit,
    row_limit: usize,
    partial: &mut bool,
) -> Result<Vec<Occurrence>, String> {
    let mut matches = Vec::new();
    let mut offset = 0;
    for raw in text.split_inclusive('\n') {
        permit.check()?;
        let line = if let Some(line) = raw.strip_suffix('\n') {
            line.strip_suffix('\r').unwrap_or(line)
        } else {
            raw
        };
        let byte = if let Some(byte) = matcher.first_positive_byte(line) {
            Some(offset + byte)
        } else if matcher.matches(line) {
            Some(offset)
        } else {
            None
        };
        if let Some(byte) = byte {
            if matches.len() == row_limit {
                *partial = true;
                break;
            }
            matches.push(Occurrence {
                byte,
                file_level: false,
            });
        }
        offset += raw.len();
    }
    Ok(matches)
}

fn file_occurrence_bytes(
    text: &str,
    starts: &[usize],
    matcher: &Orderless,
    permit: &WorkerPermit,
    row_limit: usize,
    span_limit: usize,
    partial: &mut bool,
) -> Result<Vec<Occurrence>, String> {
    permit.check()?;
    let line_at = |byte: usize| {
        starts
            .partition_point(|start| *start <= byte)
            .saturating_sub(1)
    };
    let mut rows = BTreeMap::<usize, usize>::new();
    let mut spans = 0usize;
    let mut interrupted = false;
    let mut cancelled = None;
    let complete = matcher.visit_positive_spans(text, |span| {
        if let Err(error) = permit.check() {
            cancelled = Some(error);
            interrupted = true;
            return true;
        }
        if spans == span_limit {
            interrupted = true;
            return true;
        }
        spans += 1;
        let position = if span.start == text.len() && text.ends_with('\n') {
            span.start.saturating_sub(1)
        } else {
            span.start
        };
        let first = line_at(position);
        let last = if span.start == span.end {
            first
        } else {
            line_at(span.end - 1)
        };
        for index in first..=last {
            if (index - first) % 256 == 0 {
                if let Err(error) = permit.check() {
                    cancelled = Some(error);
                    interrupted = true;
                    return true;
                }
            }
            let line_start = starts.get(index).copied().unwrap_or(0);
            let byte = if span.start == span.end {
                position
            } else {
                span.start.max(line_start)
            };
            if let Some(existing) = rows.get_mut(&line_start) {
                *existing = (*existing).min(byte);
            } else if rows.len() < row_limit {
                rows.insert(line_start, byte);
            } else {
                interrupted = true;
                return true;
            }
        }
        false
    });
    if let Some(error) = cancelled {
        return Err(error);
    }
    if !complete || interrupted {
        *partial = true;
    }
    let mut file_level = false;
    if rows.is_empty() && matcher.matches(text) && matcher.first_positive_byte(text).is_none() {
        if row_limit == 0 {
            *partial = true;
        } else {
            file_level = true;
        }
    }
    if file_level {
        Ok(vec![Occurrence {
            byte: 0,
            file_level: true,
        }])
    } else {
        Ok(rows
            .into_values()
            .map(|byte| Occurrence {
                byte,
                // Empty snapshots have no physical line to preview.
                file_level: text.is_empty(),
            })
            .collect())
    }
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
    let mut bytes = Vec::new();
    let mut partial = false;
    let output = permit
        .run_streaming(command, PROCESS_LIMIT, |chunk| {
            let retained = chunk.len().min(maximum - bytes.len());
            bytes.extend_from_slice(&chunk[..retained]);
            partial = retained < chunk.len();
            !partial
        })
        .map_err(|error| format!("Content search: {error}"))?;
    permit.check()?;
    if output.ended == Ended::TimedOut {
        return Err("Content search: ripgrep timed out".to_owned());
    }
    if !partial && !matches!(output.code(), Some(0 | 1)) {
        return Err(format!(
            "Content search: {}",
            pere_text::sanitize_label_owned(
                String::from_utf8_lossy(&output.stderr).trim().to_owned()
            )
        ));
    }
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
                "--no-ignore",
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
    let sanitized = pere_text::sanitize_label(raw);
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
