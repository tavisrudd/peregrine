//! Project definitions confirmed by per-mode syntax queries.
//!
//! The worker discovers matching files, reads coherent bounded snapshots and
//! asks the shared tags service for declarations. Context data narrows their
//! kinds; references and fallback mentions retain one lexical search.

pub(crate) mod rules;

use super::{Answer, Location, SEARCH_DEADLINE, XrefBackend, XrefQuery};
use crate::mode::ModeCapabilities as _;
use pere_core::mode::MajorMode;
use pere_syntax::definition_rules::{CharLiteral, LineSyntax};

use crate::command_name::Name;
use crate::worker::{Ended, WorkerPermit};
use serde_json::Value;
use std::{collections::HashSet, path::Path, process::Command};

const RESULT_LIMIT: usize = 80;
/// How many reference lines a lexical search lists.
const REFERENCE_LIMIT: usize = 400;

/// The `core/xref-dumb-jump` backend.
pub(crate) struct DumbJump;

impl XrefBackend for DumbJump {
    fn name(&self) -> Name {
        Name::core("xref-dumb-jump")
    }

    fn applies(&self, mode: &'static MajorMode) -> bool {
        mode.tags().is_some()
    }

    fn definitions(&self, query: &XrefQuery, permit: &WorkerPermit) -> Result<Answer, String> {
        let found = search(permit, query)?;
        if !found.is_empty() {
            return Ok(Answer::Found(found));
        }
        // A name with no declaration falls back to lexical mentions.
        let mut mentions = search_references(permit, query, RESULT_LIMIT)?;
        mentions.retain(|at| at.path != query.origin || at.line != query.origin_line);
        Ok(if mentions.is_empty() {
            Answer::Pass
        } else {
            Answer::Mentions(mentions)
        })
    }

    fn references(&self, query: &XrefQuery, permit: &WorkerPermit) -> Result<Answer, String> {
        search_references(permit, query, REFERENCE_LIMIT).map(|found| {
            if found.is_empty() {
                Answer::Pass
            } else {
                Answer::Found(found)
            }
        })
    }
}

/// The text left and right of the query's identifier at point, when point
/// is on it.
fn use_context(query: &XrefQuery) -> Option<(String, String)> {
    let source = query.source.as_deref()?;
    let point = query.point?.min(source.len());
    let start = source[..point]
        .iter()
        .rposition(|byte| *byte == b'\n')
        .map_or_default(|at| at + 1);
    let end = source[point..]
        .iter()
        .position(|byte| *byte == b'\n')
        .map_or(source.len(), |at| point + at);
    let line = std::str::from_utf8(&source[start..end]).ok()?;
    let point = point - start;
    let at = super::name_offsets(line, &query.identifier, query.mode)
        .find(|at| (*at..=at + query.identifier.len()).contains(&point))?;
    Some((
        line[..at].to_owned(),
        line[at + query.identifier.len()..].to_owned(),
    ))
}

/// Whether byte `at` of `line` is code: not inside a comment or a string
/// that the line itself opens. Comments and strings that span lines are not
/// seen.
fn in_code(syntax: &LineSyntax, line: &str, at: usize) -> bool {
    enum State {
        Code,
        Quoted(char),
        Comment(&'static str),
    }
    let mut state = State::Code;
    let mut chars = line[..at.min(line.len())].char_indices();
    while let Some((index, ch)) = chars.next() {
        let rest = &line[index..];
        match state {
            State::Code => {
                if syntax
                    .line_comments
                    .iter()
                    .any(|token| rest.starts_with(token))
                {
                    return false;
                }
                if let Some((open, close)) = syntax
                    .block_comments
                    .iter()
                    .find(|(open, _)| rest.starts_with(open))
                {
                    state = State::Comment(close);
                    for _ in 1..open.chars().count() {
                        chars.next();
                    }
                } else if let Some(skip) = char_literal(syntax, line, index) {
                    for _ in 1..skip {
                        chars.next();
                    }
                } else if syntax.quotes.contains(&ch) {
                    state = State::Quoted(ch);
                }
            }
            State::Quoted(quote) => {
                if ch == '\\' {
                    chars.next();
                } else if ch == quote {
                    state = State::Code;
                }
            }
            State::Comment(close) => {
                if rest.starts_with(close) {
                    for _ in 1..close.chars().count() {
                        chars.next();
                    }
                    state = State::Code;
                }
            }
        }
    }
    matches!(state, State::Code)
}

/// The length in characters of the character literal at byte `at` of
/// `line`, if one starts there: `'x'` or `'\''` for a quoted form, `?x` or
/// `?\"` after a prefix that no symbol character precedes.
fn char_literal(syntax: &LineSyntax, line: &str, at: usize) -> Option<usize> {
    let mut chars = line[at..].chars();
    let first = chars.next()?;
    match syntax.char_literal? {
        CharLiteral::Quoted(quote) if first == quote => {
            let escaped = chars.next()? == '\\';
            if escaped {
                chars.next()?;
            }
            (chars.next()? == quote).then_some(if escaped { 4 } else { 3 })
        }
        CharLiteral::Prefixed(prefix) if first == prefix => {
            let before = line[..at].chars().next_back();
            if before.is_some_and(|ch| !ch.is_whitespace() && !"('".contains(ch)) {
                return None;
            }
            let escaped = chars.next()? == '\\';
            if escaped {
                chars.next()?;
            }
            Some(if escaped { 3 } else { 2 })
        }
        _ => None,
    }
}

/// Standard base64, as rg's JSON output uses for non-UTF-8 data.
fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let mut bytes = Vec::with_capacity(text.len() / 4 * 3);
    let mut buffer = 0u32;
    let mut bits = 0;
    for byte in text.bytes().filter(|byte| *byte != b'=') {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        buffer = (buffer << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            bytes.push((buffer >> bits) as u8);
            buffer &= (1 << bits) - 1;
        }
    }
    Some(bytes)
}

/// One line `rg` reported: its location, and the line's text for the
/// rules.
struct Hit {
    location: Location,
}

/// The hit an `rg --json` line reports, its column on the first whole
/// occurrence of `name` that `mode`'s line syntax counts as code.
fn hit_from_json(line: &str, root: &Path, name: &str, mode: &'static MajorMode) -> Option<Hit> {
    let event: Value = serde_json::from_str(line).ok()?;
    if event.get("type")?.as_str()? != "match" {
        return None;
    }
    let data = event.get("data")?;
    // rg reports a name that is not UTF-8 as base64 `bytes`.
    let reported = data.get("path")?;
    let filename: std::ffi::OsString = match reported.get("text").and_then(Value::as_str) {
        Some(text) => text.into(),
        None => std::os::unix::ffi::OsStringExt::from_vec(base64_decode(
            reported.get("bytes")?.as_str()?,
        )?),
    };
    let path = Path::new(&filename);
    let path = if path.is_absolute() {
        path.to_owned()
    } else {
        root.join(path)
    };
    let line = data.get("line_number")?.as_u64()? as usize;
    let lines = data.get("lines")?;
    let text = match lines.get("text").and_then(Value::as_str) {
        Some(text) => text.to_owned(),
        None => {
            let mut decoded = base64_decode(lines.get("bytes")?.as_str()?)?;
            pere_text::replace_invalid_utf8(&mut decoded);
            String::from_utf8(decoded).ok()?
        }
    };
    let snippet = super::snippet(&text);
    let syntax = mode.definition_rules().map(|rules| &rules.syntax);
    let column = super::name_offsets(&text, name, mode)
        .find(|at| syntax.is_none_or(|syntax| in_code(syntax, &text, *at)))
        .map(|at| text[..at].chars().count() + 1);
    Some(Hit {
        location: Location {
            path,
            line,
            column,
            snippet,
        },
    })
}

/// Search the project for definitions of the query's identifier in files
/// of its mode, keeping the kinds the use at point can refer to.
fn search(permit: &WorkerPermit, query: &XrefQuery) -> Result<Vec<Location>, String> {
    search_tags(permit, query)
}

/// Literal candidate discovery and syntax confirmation share one worker permit.
/// Only confirmed declarations count toward the result limit; calls and comments
/// cannot crowd out definitions before ranking or context narrowing.
fn search_tags(permit: &WorkerPermit, query: &XrefQuery) -> Result<Vec<Location>, String> {
    use std::os::unix::ffi::OsStringExt;
    let rules = query.mode.definition_rules();
    let wanted = use_context(query)
        .and_then(|(left, right)| rules.and_then(|rules| rules.context_kinds(&left, &right)))
        .filter(|kinds| !kinds.is_empty());
    let mut command = Command::new("rg");
    command.args([
        "--fixed-strings",
        "--files-with-matches",
        "--null",
        "--case-sensitive",
        "--max-filesize=2M",
    ]);
    search_globs(&mut command, query);
    command.arg("--").arg(&query.identifier).arg(&query.root);
    let mut pending = Vec::new();
    let mut found = Vec::new();
    let mut seen = HashSet::new();
    let mut failure = None;
    let output = permit
        .run_streaming(&mut command, SEARCH_DEADLINE, |chunk| {
            pending.extend_from_slice(chunk);
            let mut consumed = 0;
            while let Some(end) = pending[consumed..].iter().position(|byte| *byte == 0) {
                let reported =
                    std::ffi::OsString::from_vec(pending[consumed..consumed + end].to_vec());
                consumed += end + 1;
                // rg reports paths relative to its working directory, already
                // including the supplied search root when that root is relative.
                let path = Path::new(&reported).to_owned();
                if !seen.insert(path.clone()) {
                    continue;
                }
                if let Err(error) = permit.check() {
                    failure = Some(error);
                    return false;
                }
                // The session catalog selects each candidate's grammar, including
                // derived modes in one search family such as TypeScript and TSX;
                // a file it gives another family is not a candidate.
                let Some((grammar, language)) = query
                    .catalog
                    .in_search_family(&path, query.mode)
                    .and_then(|mode| mode.tags())
                else {
                    continue;
                };
                match super::project_tags::read(&path, grammar, &language, permit) {
                    Ok((snapshot, definitions)) => {
                        let index = super::resource_index(&snapshot);
                        for definition in definitions.iter().filter(|definition| {
                            snapshot.bytes.get(definition.name.clone())
                                == Some(query.identifier.as_bytes())
                        }) {
                            let location = super::location_in(&index, &path, definition.name.start);
                            let relevant =
                                wanted.is_some_and(|kinds| kinds.contains(&definition.kind));
                            found.push((location, relevant));
                            if found.len() >= REFERENCE_LIMIT {
                                return false;
                            }
                        }
                    }
                    Err(super::project_tags::Error::Read) => {
                        // A removed, changed or oversized file grants no source proof.
                        if let Err(error) = permit.check() {
                            failure = Some(error);
                            return false;
                        }
                    }
                    Err(super::project_tags::Error::Tags(error)) => {
                        failure = Some(error);
                        return false;
                    }
                }
            }
            pending.drain(..consumed);
            true
        })
        .map_err(|error| format!("Could not start rg: {error}"))?;
    if permit.cancelled() {
        return Err("Definition search cancelled".to_owned());
    }
    if let Some(error) = failure
        && (found.is_empty()
            || !permit
                .deadline()
                .is_some_and(|due| std::time::Instant::now() >= due))
    {
        return Err(error);
    }
    match output.ended {
        Ended::Cancelled => return Err("Definition search cancelled".to_owned()),
        Ended::TimedOut if found.is_empty() => return Err("Definition search timed out".to_owned()),
        Ended::Exited(status)
            if !status.success() && status.code() != Some(1) && found.is_empty() =>
        {
            return Err(format!("rg exited with {status}"));
        }
        _ => {}
    }
    let narrowed = found.iter().any(|(_, wanted)| *wanted);
    let mut locations = sorted_from_origin(
        query,
        found
            .into_iter()
            .filter(|(_, wanted)| !narrowed || *wanted)
            .map(|(location, _)| location),
    );
    locations.truncate(RESULT_LIMIT);
    Ok(locations)
}

/// Discovery globs only narrow the search; hits and candidates are kept
/// only when the session catalog selects a mode of the query's family.
fn search_globs(command: &mut Command, query: &XrefQuery) {
    command.args(
        query
            .catalog
            .file_globs(query.mode)
            .iter()
            .map(|glob| format!("--glob={glob}")),
    );
    // Last-match glob precedence preserves generated-directory exclusions.
    command.args([
        "--glob=!**/target/**",
        "--glob=!**/node_modules/**",
        "--glob=!**/result/**",
    ]);
}

/// Search the project for every line naming the query's identifier as a
/// whole symbol in code, in files of its mode: lexical references, from
/// text alone.
fn search_references(
    permit: &WorkerPermit,
    query: &XrefQuery,
    limit: usize,
) -> Result<Vec<Location>, String> {
    // The generic search puts every backend's references in reading order.
    let found = run_search(
        permit,
        query,
        &["--fixed-strings", "--word-regexp"],
        &query.identifier,
        limit,
        |hit| hit.location.column.is_some().then_some(hit.location),
    )?;
    Ok(sorted_from_origin(query, found.into_iter()))
}

/// `locations` from the origin outward, as dumb-jump ranks them: the
/// origin's file first, nearest above point first, then other files by
/// path and line.
fn sorted_from_origin(
    query: &XrefQuery,
    locations: impl Iterator<Item = Location>,
) -> Vec<Location> {
    let mut locations: Vec<_> = locations.collect();
    locations.sort_by(|a, b| {
        let key = |at: &Location| {
            let here = at.path == query.origin;
            (
                !here,
                !here || at.line > query.origin_line,
                if here {
                    at.line.abs_diff(query.origin_line)
                } else {
                    0
                },
            )
        };
        key(a)
            .cmp(&key(b))
            .then_with(|| a.path.cmp(&b.path))
            .then(a.line.cmp(&b.line))
    });
    locations
}

/// Runs `rg` with `pattern` and `extra` arguments over the files of the
/// query's mode under its root, keeping what `confirm` makes of each line it
/// reports, up to `limit` of them.
fn run_search<T>(
    permit: &WorkerPermit,
    query: &XrefQuery,
    extra: &[&str],
    pattern: &str,
    limit: usize,
    mut confirm: impl FnMut(Hit) -> Option<T>,
) -> Result<Vec<T>, String> {
    let (root, mode) = (&query.root, query.mode);
    let mut command = Command::new("rg");
    command.args(extra).args([
        "--json",
        "--case-sensitive",
        "--line-number",
        "--max-columns=400",
        "--max-columns-preview",
        "--max-filesize=2M",
    ]);
    search_globs(&mut command, query);
    command.arg("--").arg(pattern).arg(root);
    let mut hits = Vec::new();
    let mut seen = HashSet::new();
    let mut pending = Vec::new();
    // Parse whole lines as they stream in; stop `rg` once the list is full.
    let output = permit
        .run_streaming(&mut command, SEARCH_DEADLINE, |chunk| {
            pending.extend_from_slice(chunk);
            let mut start = 0;
            while let Some(end) = pending[start..].iter().position(|byte| *byte == b'\n') {
                let line = String::from_utf8_lossy(&pending[start..start + end]);
                if let Some(hit) =
                    hit_from_json(&line, root, &query.identifier, mode).filter(|hit| {
                        query
                            .catalog
                            .in_search_family(&hit.location.path, mode)
                            .is_some()
                    })
                    && seen.insert((hit.location.path.clone(), hit.location.line))
                {
                    hits.extend(confirm(hit));
                }
                start += end + 1;
                if hits.len() >= limit {
                    return false;
                }
            }
            pending.drain(..start);
            true
        })
        .map_err(|error| format!("Could not start rg: {error}"))?;
    match output.ended {
        Ended::Cancelled => return Err("Definition search cancelled".to_owned()),
        Ended::TimedOut if hits.is_empty() => return Err("Definition search timed out".to_owned()),
        Ended::Exited(status)
            if !status.success() && status.code() != Some(1) && hits.is_empty() =>
        {
            return Err(format!("rg exited with {status}"));
        }
        _ => {}
    }
    Ok(hits)
}

#[cfg(test)]
mod tests;
