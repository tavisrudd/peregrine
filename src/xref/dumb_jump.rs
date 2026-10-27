//! Project definitions confirmed by per-mode syntax queries.
//!
//! The worker discovers matching files, reads coherent bounded snapshots and
//! asks the shared tags service for declarations. Context data narrows their
//! kinds; references and fallback mentions retain one lexical search.

pub(crate) mod rules;

use self::rules::{CharLiteral, LineSyntax};
use super::{Answer, Location, XrefBackend, XrefQuery, SEARCH_DEADLINE};
use crate::mode::MajorMode;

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
        .map_or(0, |at| at + 1);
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
            ov_text::replace_invalid_utf8(&mut decoded);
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
    search_globs(&mut command, query.mode);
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
                let path = Path::new(&reported);
                let path = if path.is_absolute() {
                    path.to_owned()
                } else {
                    query.root.join(path)
                };
                if !seen.insert(path.clone()) {
                    continue;
                }
                if let Err(error) = permit.check() {
                    failure = Some(error);
                    return false;
                }
                // The loader selects each candidate's grammar, including derived
                // modes in one search family such as TypeScript and TSX.
                let candidate_mode = crate::mode::mode_for(&path);
                let Some((grammar, language)) = candidate_mode.tags() else {
                    continue;
                };
                match super::project_tags::read(&path, grammar, &language, permit) {
                    Ok((snapshot, definitions)) => {
                        let index = super::SourceIndex::from_resource(&snapshot);
                        for definition in definitions.iter().filter(|definition| {
                            snapshot.bytes.get(definition.name.clone())
                                == Some(query.identifier.as_bytes())
                        }) {
                            let location = index.location(&path, definition.name.start);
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
    if let Some(error) = failure {
        if found.is_empty()
            || !permit
                .deadline()
                .is_some_and(|due| std::time::Instant::now() >= due)
        {
            return Err(error);
        }
    }
    match output.ended {
        Ended::Cancelled => return Err("Definition search cancelled".to_owned()),
        Ended::TimedOut if found.is_empty() => return Err("Definition search timed out".to_owned()),
        Ended::Exited(status)
            if !status.success() && status.code() != Some(1) && found.is_empty() =>
        {
            return Err(format!("rg exited with {status}"))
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

fn search_globs(command: &mut Command, mode: &'static MajorMode) {
    command.args(
        crate::mode::file_globs(mode)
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
    search_globs(&mut command, mode);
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
                if let Some(hit) = hit_from_json(&line, root, &query.identifier, mode) {
                    if seen.insert((hit.location.path.clone(), hit.location.line)) {
                        hits.extend(confirm(hit));
                    }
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
mod tests {
    use super::*;
    use crate::mode::{EMACS_LISP_MODE, RUST_MODE};
    use crate::worker::WorkerJob;
    use std::{path::PathBuf, sync::Arc};

    /// A Rust query for `name` from line 1 of `origin`, with no text at point.
    fn rust_query(root: &Path, origin: &Path, name: &str) -> XrefQuery {
        XrefQuery {
            identifier: name.to_owned(),
            origin: origin.to_owned(),
            origin_line: 1,
            mode: &RUST_MODE,
            root: root.to_owned(),
            source: None,
            point: None,
        }
    }

    #[test]
    fn rg_snippets_lose_terminal_controls() {
        let line = r#"{"type":"match","data":{"path":{"text":"evil.rs"},"lines":{"text":"fn x() {} // \u001b]2;PWNED\u0007\ttail\r\n"},"line_number":3}}"#;
        let candidate = hit_from_json(line, Path::new("/repo"), "x", &RUST_MODE)
            .unwrap()
            .location;
        assert_eq!(candidate.snippet, "fn x() {} // ?]2;PWNED? tail");
    }

    #[test]
    fn byte_snippets_keep_candidates_and_use_shared_safe_display() {
        use std::os::unix::ffi::OsStrExt;
        for path in [
            serde_json::json!({"text": "ordinary.rs"}),
            serde_json::json!({"bytes": "Y2Fm6S5ycw=="}),
        ] {
            let event = serde_json::json!({
                "type": "match",
                "data": {
                    "path": path,
                    "lines": {"bytes": "Zm4gbmVlZGxlKCkge30gLy8g/wkbXTI7QkFEByDChSDigK4NCg=="},
                    "line_number": 7,
                }
            });
            let candidate =
                hit_from_json(&event.to_string(), Path::new("/repo"), "needle", &RUST_MODE)
                    .unwrap()
                    .location;
            let expected = if path.get("text").is_some() {
                b"/repo/ordinary.rs".as_slice()
            } else {
                b"/repo/caf\xe9.rs".as_slice()
            };
            assert_eq!(candidate.path.as_os_str().as_bytes(), expected);
            assert_eq!(candidate.line, 7);
            assert_eq!(candidate.snippet, "fn needle() {} // ? ?]2;BAD? ? ?");
        }
    }

    #[test]
    fn definition_search_retains_real_byte_snippets() {
        if Command::new("rg").arg("--version").output().is_err() {
            return;
        }
        let root = std::env::temp_dir().join(format!("ov-xref-bytes-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let byte_path = root.join("byte_comment.rs");
        std::fs::write(
            &byte_path,
            b"// header\nfn needle() { /* \xff \xce\xbb */ }\n",
        )
        .unwrap();
        let ordinary = root.join("ordinary.rs");
        std::fs::write(&ordinary, "fn needle() {} // Unicode λ\n").unwrap();
        let search_root = root.clone();
        let origin = ordinary.clone();
        let found = WorkerJob::spawn_with_deadline(
            "Byte definition regression",
            SEARCH_DEADLINE,
            move |permit| search(permit, &rust_query(&search_root, &origin, "needle")),
        )
        .wait_result()
        .unwrap();
        assert_eq!(found.len(), 2, "{found:?}");
        let bytes = found
            .iter()
            .find(|candidate| candidate.path == byte_path)
            .unwrap();
        assert_eq!(bytes.line, 2);
        assert_eq!(bytes.snippet, "fn needle() { /* ? λ */ }");
        let text = found
            .iter()
            .find(|candidate| candidate.path == ordinary)
            .unwrap();
        assert_eq!(text.line, 1);
        assert_eq!(text.snippet, "fn needle() {} // Unicode λ");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn language_families_confirm_project_declarations_and_exact_columns() {
        use crate::mode::*;
        let cases: &[(&str, &MajorMode, &str, &str)] = &[
            (
                "mjs",
                &JS_MODULE_MODE,
                "export function needle() {}\nneedle(); // needle\n",
                "needle",
            ),
            (
                "js",
                &JS_MODE,
                "function needle() {}\nneedle();\n",
                "needle",
            ),
            (
                "tsx",
                &TSX_MODE,
                "const needle = () => <b/>;\nneedle();\n",
                "needle",
            ),
            (
                "py",
                &PYTHON_MODE,
                "def needle(): pass\nneedle()\n",
                "needle",
            ),
            ("go", &GO_MODE, "package main\nfunc needle() {}\n", "needle"),
            (
                "el",
                &EMACS_LISP_MODE,
                "(defun needle () nil)\n(needle)\n",
                "needle",
            ),
            ("c", &C_MODE, "int needle(void) { return 1; }\n", "needle"),
            (
                "sh",
                &BASH_MODE,
                "needle() { echo ok; }\nneedle\n",
                "needle",
            ),
            (
                "sql",
                &SQL_MODE,
                "CREATE TABLE needle (id INTEGER);\nSELECT * FROM needle;\n",
                "needle",
            ),
            ("hs", &HASKELL_MODE, "needle x = x\n", "needle"),
            ("hs-boot", &HASKELL_MODE, "needle :: Int -> Int\n", "needle"),
            (
                "lean",
                &LEAN_MODE,
                "def needle : Nat := 1\n#check needle\n",
                "needle",
            ),
            (
                "nu",
                &NUSHELL_MODE,
                "def needle [] { 1 }\nneedle\n",
                "needle",
            ),
            (
                "tex",
                &LATEX_MODE,
                "\\section{Résumé}\\label{sec:needle}\n\\ref{sec:needle}\n",
                "sec:needle",
            ),
            (
                "tex",
                &LATEX_MODE,
                "\\newcommand{\\needle}{value}\n\\needle{}\n",
                "\\needle",
            ),
        ];
        let root =
            std::env::temp_dir().join(format!("ov-xref-language-facts-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        for (index, (extension, mode, text, name)) in cases.iter().enumerate() {
            let directory = root.join(index.to_string());
            std::fs::create_dir_all(&directory).unwrap();
            let definition = directory.join(format!("definition.{extension}"));
            std::fs::write(&definition, text).unwrap();
            let query = XrefQuery {
                mode,
                ..rust_query(&directory, &definition, name)
            };
            let found = search(&WorkerPermit::for_test(), &query).unwrap();
            assert_eq!(found.len(), 1, "{}: {found:?}", mode.label);
            let byte = text.find(name).unwrap();
            let start = text[..byte].rfind('\n').map_or(0, |at| at + 1);
            assert_eq!(found[0].column, Some(text[start..byte].chars().count() + 1));
            assert_eq!(found[0].line, text[..byte].matches('\n').count() + 1);
        }
        // A module origin must find a declaration in a plain JavaScript file.
        let directory = root.join("family");
        std::fs::create_dir_all(&directory).unwrap();
        let origin = directory.join("caller.mjs");
        let target = directory.join("definition.js");
        std::fs::write(&origin, "needle();\n").unwrap();
        std::fs::write(&target, "export function needle() {}\n").unwrap();
        let query = XrefQuery {
            mode: &JS_MODULE_MODE,
            ..rust_query(&directory, &origin, "needle")
        };
        assert_eq!(
            search(&WorkerPermit::for_test(), &query).unwrap()[0].path,
            target
        );
        let origin = directory.join("caller.hs");
        let target = directory.join("definition.hs-boot");
        std::fs::write(&origin, "caller = needle 1\n").unwrap();
        std::fs::write(&target, "needle :: Int -> Int\n").unwrap();
        let query = XrefQuery {
            mode: mode_for(&origin),
            ..rust_query(&directory, &origin, "needle")
        };
        assert_eq!(
            search(&WorkerPermit::for_test(), &query).unwrap()[0].path,
            target
        );
        std::fs::write(
            &target,
            "needle :: Int -> Int\nneedle 0 = 0\nneedle x = x\n",
        )
        .unwrap();
        let locations = search(&WorkerPermit::for_test(), &query).unwrap();
        assert_eq!(
            locations
                .iter()
                .map(|location| (location.line, location.column))
                .collect::<Vec<_>>(),
            [(1, Some(1)), (2, Some(1)), (3, Some(1))]
        );
        std::fs::write(
            &target,
            "data Pair a = a `MkPair` a\nleft `combine` right = left + right\n",
        )
        .unwrap();
        std::fs::write(
            &origin,
            "caller x y = x `combine` y\nother x y = x `MkPair` y\n",
        )
        .unwrap();
        for (name, line, column) in [("MkPair", 1, 18), ("combine", 2, 7)] {
            let query = XrefQuery {
                mode: mode_for(&origin),
                ..rust_query(&directory, &origin, name)
            };
            let locations = search(&WorkerPermit::for_test(), &query).unwrap();
            assert_eq!(locations.len(), 1, "{name}: {locations:?}");
            assert_eq!(
                (&locations[0].path, locations[0].line, locations[0].column),
                (&target, line, Some(column))
            );
        }
        let origin = directory.join("caller.ts");
        let target = directory.join("jsx.tsx");
        std::fs::write(&origin, "jsx_needle();\n").unwrap();
        std::fs::write(&target, "export const jsx_needle = () => <b/>;\n").unwrap();
        let query = XrefQuery {
            mode: &TYPESCRIPT_MODE,
            ..rust_query(&directory, &origin, "jsx_needle")
        };
        assert_eq!(
            search(&WorkerPermit::for_test(), &query).unwrap()[0].path,
            target
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn multiline_comments_and_string_contents_are_not_definitions() {
        let root =
            std::env::temp_dir().join(format!("ov-xref-syntax-proof-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("proof.rs");
        std::fs::write(&path, "/*\nfn needle() {}\n*/\nconst TEXT: &str = r#\"\nfn needle() {}\n\"#;\nfn needle() {}\n").unwrap();
        let found = search(
            &WorkerPermit::for_test(),
            &rust_query(&root, &path, "needle"),
        )
        .unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].line, 7);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn comments_and_strings_on_the_line_are_not_code() {
        let rust = &rules::RUST.syntax;
        let at = |line: &str| line.find("x").unwrap();
        for line in ["x()", "f(\"a\\\"\", x)", "/* c */ x", "'a' x"] {
            assert!(in_code(rust, line, at(line)), "{line:?}");
        }
        for line in ["// x", "f(); // x", "\"a x\"", "/* x */", "\"\\\" x\""] {
            assert!(!in_code(rust, line, at(line)), "{line:?}");
        }
        // A quote in a character literal opens no string.
        for line in ["f('\"', x)", "f('\\'', x)", "fn f<'a>(x: &'a str)"] {
            assert!(in_code(rust, line, at(line)), "{line:?}");
        }
        let lisp = &rules::EMACS_LISP.syntax;
        assert!(!in_code(lisp, "(f) ; x", 6));
        assert!(in_code(lisp, "(f ?\" x)", 6));
        assert!(in_code(lisp, "(f ?\\\" x)", 7));
        let python = &rules::PYTHON.syntax;
        assert!(!in_code(python, "'x'", 1));
        assert!(!in_code(python, "# x", 2));
    }

    /// A temporary project of `files`, removed on drop.
    struct Project(PathBuf);

    impl Project {
        fn new(tag: &str, files: &[(&str, &str)]) -> Self {
            let root = std::env::temp_dir().join(format!("ov-xref-{tag}-{}", std::process::id()));
            for (path, text) in files {
                let path = root.join(path);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, text).unwrap();
            }
            Self(root.canonicalize().unwrap())
        }

        /// A query for the name at the first occurrence of `at` in `file`,
        /// point on its first character.
        fn query(&self, mode: &'static MajorMode, file: &str, at: &str, name: &str) -> XrefQuery {
            let origin = self.0.join(file);
            let text = std::fs::read_to_string(&origin).unwrap();
            let point = text.find(at).unwrap() + at.find(name).unwrap();
            XrefQuery {
                identifier: name.to_owned(),
                origin_line: text[..point].matches('\n').count() + 1,
                origin,
                mode,
                root: self.0.clone(),
                source: Some(Arc::new(crate::resource::ResourceBytes::new(
                    text.into_bytes(),
                ))),
                point: Some(point),
            }
        }

        /// What dumb-jump answers for `query`, as file names and lines.
        fn answer(&self, query: &XrefQuery) -> (&'static str, Vec<(String, usize)>) {
            let places = |found: Vec<Location>| {
                found
                    .iter()
                    .map(|at| {
                        let file = at.path.strip_prefix(&self.0).unwrap();
                        (file.to_string_lossy().into_owned(), at.line)
                    })
                    .collect()
            };
            match DumbJump
                .definitions(query, &WorkerPermit::for_test())
                .unwrap()
            {
                Answer::Found(found) => ("found", places(found)),
                Answer::Mentions(found) => ("mentions", places(found)),
                Answer::Pass => ("pass", Vec::new()),
            }
        }
    }

    impl Drop for Project {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn rg_available() -> bool {
        Command::new("rg").arg("--version").output().is_ok()
    }

    #[test]
    fn the_use_context_narrows_rust_definitions() {
        if !rg_available() {
            return;
        }
        let project = Project::new(
            "rust-context",
            &[
                (
                    "lib.rs",
                    "pub struct Items {\n    len: usize,\n}\n\nimpl Items {\n    pub const fn len(&self) -> usize {\n        3\n    }\n}\n\npub mod core {}\n\npub(crate) const fn core() {}\n\npub enum Answer {\n    Found(u8),\n    Pass,\n}\n",
                ),
                (
                    "uses.rs",
                    "fn f(items: Items) -> Answer {\n    items.len();\n    items.len;\n    core::x();\n    core();\n    Found(1)\n}\n",
                ),
            ],
        );
        let ask =
            |at: &str, name: &str| project.answer(&project.query(&RUST_MODE, "uses.rs", at, name));
        let lib = |line: usize| ("found", vec![("lib.rs".to_owned(), line)]);
        assert_eq!(ask("items.len()", "len"), lib(6));
        assert_eq!(ask("items.len;", "len"), lib(2));
        assert_eq!(ask("core::x", "core"), lib(11));
        assert_eq!(ask("core()", "core"), lib(13));
        assert_eq!(ask("Found(1)", "Found"), lib(16));
        // A type position keeps only the type.
        assert_eq!(ask("-> Answer", "Answer"), lib(15));
    }

    #[test]
    fn lines_matching_only_a_rule_head_do_not_crowd_out_definitions() {
        if !rg_available() {
            return;
        }
        // Each call line matches the field and variable rules' heads (the
        // name at the start of a line), so `rg` reports it; only the whole
        // rules can tell it is no definition.
        let calls = "    search(1);\n".repeat(120);
        let defs = format!("fn caller() {{\n{calls}}}\n\npub fn search() {{}}\n");
        let project = Project::new(
            "crowded",
            &[
                ("defs.rs", &defs),
                ("use.rs", "fn u() {\n    search();\n}\n"),
            ],
        );
        let query = project.query(&RUST_MODE, "use.rs", "search()", "search");
        assert_eq!(
            project.answer(&query),
            ("found", vec![("defs.rs".to_owned(), 124)])
        );
    }

    #[test]
    fn lisp_names_keep_their_hyphens_and_calls_find_functions() {
        if !rg_available() {
            return;
        }
        let project = Project::new(
            "elisp",
            &[
                (
                    "ov.el",
                    "(defvar ov-open nil)\n(defun ov-open (file) file)\n(defun ov-open-file (file) file)\n(defun ov-open* (file) file)\n",
                ),
                ("use.el", "(ov-open \"a\")\n(setq x ov-open)\n(ov-open* 1)\n"),
            ],
        );
        let ask = |at: &str, name: &str| {
            project.answer(&project.query(&EMACS_LISP_MODE, "use.el", at, name))
        };
        let ov = |line: usize| ("found", vec![("ov.el".to_owned(), line)]);
        assert_eq!(ask("(ov-open \"a\")", "ov-open"), ov(2));
        assert_eq!(ask("ov-open)", "ov-open"), ov(1));
        // A name ending in punctuation, which has no word boundary.
        assert_eq!(ask("(ov-open* 1)", "ov-open*"), ov(4));
    }

    #[test]
    fn a_name_no_rule_finds_answers_with_its_mentions_outside_comments() {
        if !rg_available() {
            return;
        }
        let project = Project::new(
            "mentions",
            &[
                (
                    "a.rs",
                    "fn f() {\n    helper!(x);\n    // helper here\n    let s = \"helper\";\n}\n",
                ),
                ("b.rs", "fn g() {\n    helper!(y);\n    helper!(z);\n}\n"),
            ],
        );
        let b = |line: usize| ("b.rs".to_owned(), line);
        // Other files read by path and line, not by distance from point.
        let query = project.query(&RUST_MODE, "a.rs", "helper!(x)", "helper");
        assert_eq!(project.answer(&query), ("mentions", vec![b(2), b(3)]));
        // The origin's own file comes first.
        let from_b = project.query(&RUST_MODE, "b.rs", "helper!(z)", "helper");
        assert_eq!(
            project.answer(&from_b),
            ("mentions", vec![b(2), ("a.rs".to_owned(), 2)])
        );
        let references =
            search_references(&WorkerPermit::for_test(), &query, REFERENCE_LIMIT).unwrap();
        assert_eq!(references.len(), 3, "{references:?}");
    }

    #[test]
    fn lexical_references_list_whole_symbols() {
        if Command::new("rg").arg("--version").output().is_err() {
            return;
        }
        let root = std::env::temp_dir().join(format!("ov-xref-refs-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let origin = root.join("b.rs");
        std::fs::write(
            root.join("a.rs"),
            "fn x() { make_item(); }\nfn y() { make_item_too(); }\n",
        )
        .unwrap();
        std::fs::write(
            &origin,
            "fn z() {}\npub fn make_item() {}\nfn w() { make_item() }\n",
        )
        .unwrap();
        let query = XrefQuery {
            origin_line: 3,
            ..rust_query(&root, &origin, "make_item")
        };
        let found = search_references(&WorkerPermit::for_test(), &query, REFERENCE_LIMIT).unwrap();
        let mut places: Vec<_> = found
            .iter()
            .map(|at| {
                (
                    at.path.file_name().unwrap().to_string_lossy().into_owned(),
                    at.line,
                    at.column,
                )
            })
            .collect();
        places.sort();
        assert_eq!(
            places,
            [
                ("a.rs".to_owned(), 1, Some(10)),
                ("b.rs".to_owned(), 2, Some(8)),
                ("b.rs".to_owned(), 3, Some(10)),
            ]
        );
        let origin = root.join("caller.hs");
        std::fs::write(
            &origin,
            "caller = needle' 1\n-- needle'\ntext = \"needle'\"\n",
        )
        .unwrap();
        std::fs::write(root.join("decl.hs-boot"), "needle' :: Int -> Int\n").unwrap();
        let query = XrefQuery {
            mode: crate::mode::mode_for(&origin),
            ..rust_query(&root, &origin, "needle'")
        };
        let found = search_references(&WorkerPermit::for_test(), &query, REFERENCE_LIMIT).unwrap();
        let places: Vec<_> = found
            .iter()
            .map(|at| {
                (
                    at.path.file_name().unwrap().to_string_lossy().into_owned(),
                    at.line,
                    at.column,
                )
            })
            .collect();
        assert_eq!(
            places,
            [
                ("caller.hs".to_owned(), 1, Some(10)),
                ("decl.hs-boot".to_owned(), 1, Some(1))
            ]
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rg_finds_project_definition_without_matching_uses() {
        if Command::new("rg").arg("--version").output().is_err() {
            return;
        }
        let root = std::env::temp_dir().join(format!("ov-xref-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let origin = root.join("caller.rs");
        let definition = root.join("definition.rs");
        std::fs::write(&origin, "fn caller() { make_item(); }\n").unwrap();
        std::fs::write(&definition, "pub(crate) fn make_item() {}\n").unwrap();
        std::fs::write(root.join("other.rs"), "struct Make_item;\n").unwrap();
        let found = search(
            &WorkerPermit::for_test(),
            &rust_query(&root, &origin, "make_item"),
        )
        .unwrap();
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].path, definition);
        assert_eq!(found[0].line, 1);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn definition_search_excludes_generated_directories_after_mode_globs() {
        if Command::new("rg").arg("--version").output().is_err() {
            return;
        }
        let root = std::env::temp_dir().join(format!("ov-xref-exclusions-{}", std::process::id()));
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::write(
            root.join(".gitignore"),
            "target/\nnode_modules/\nresult/\nignored.rs\n",
        )
        .unwrap();
        let paths = [
            "ordinary.rs",
            "ignored.rs",
            "nested/ordinary_nested.rs",
            "target/generated.rs",
            "node_modules/dependency.rs",
            "result/result.rs",
            "nested/target/generated.rs",
            "nested/node_modules/dependency.rs",
            "nested/result/result.rs",
            "nested/deeper/target/generated.rs",
        ];
        for path in paths {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "fn needle() {}\n").unwrap();
        }
        std::fs::write(root.join("not_rust.txt"), "fn needle() {}\n").unwrap();
        let cwd = std::env::current_dir().unwrap();
        let mut relative = PathBuf::new();
        for component in cwd.components() {
            if matches!(component, std::path::Component::Normal(_)) {
                relative.push("..");
            }
        }
        relative.push(root.strip_prefix("/").unwrap());
        // Repeat without ignores: explicit exclusions must stand on their own.
        for ignored in [true, false] {
            if !ignored {
                std::fs::remove_file(root.join(".gitignore")).unwrap();
            }
            for search_root in [&root, &relative] {
                let search_root = search_root.clone();
                let absolute_root = search_root.is_absolute();
                let origin = root.join("ordinary.rs");
                let found = WorkerJob::spawn_with_deadline(
                    "Definition exclusion regression",
                    SEARCH_DEADLINE,
                    move |permit| search(permit, &rust_query(&search_root, &origin, "needle")),
                )
                .wait_result()
                .unwrap();
                if absolute_root {
                    let mut paths: Vec<_> = found
                        .iter()
                        .map(|candidate| candidate.path.clone())
                        .collect();
                    paths.sort();
                    let mut expected = vec![
                        root.join("ordinary.rs"),
                        root.join("ignored.rs"),
                        root.join("nested/ordinary_nested.rs"),
                    ];
                    expected.sort();
                    assert_eq!(paths, expected);
                }
                let mut names: Vec<_> = found
                    .iter()
                    .map(|candidate| {
                        candidate
                            .path
                            .file_name()
                            .unwrap()
                            .to_string_lossy()
                            .into_owned()
                    })
                    .collect();
                names.sort();
                assert_eq!(names, ["ignored.rs", "ordinary.rs", "ordinary_nested.rs"]);
            }
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    /// Times definition searches over this repository from `src/tui.rs`,
    /// with point on each name's first whole occurrence there. Comparisons
    /// use the frozen-repository recipe in `docs/context/measurement.org`;
    /// the live checkout is for exploratory runs. Run with
    /// `scripts/guarded-cargo test --release dumb_jump_cost -- --ignored --nocapture`.
    /// `OV_DUMB_JUMP_NAMES` (comma-separated) and `OV_DUMB_JUMP_ROUNDS`
    /// override the defaults.
    #[test]
    #[ignore]
    fn dumb_jump_cost() {
        let var = |name: &str| std::env::var(name).ok();
        let names = var("OV_DUMB_JUMP_NAMES")
            .unwrap_or_else(|| "poll,Location,search,run_core,MajorMode,core,len".into());
        let rounds: usize = var("OV_DUMB_JUMP_ROUNDS").map_or(9, |rounds| rounds.parse().unwrap());
        let origin = std::fs::canonicalize("src/tui.rs").unwrap();
        let root = std::fs::canonicalize(".").unwrap();
        let text = std::fs::read_to_string(&origin).unwrap();
        let source = Arc::new(crate::resource::ResourceBytes::new(
            text.as_bytes().to_vec(),
        ));
        for name in names.split(',') {
            let point = text
                .match_indices(name)
                .map(|(at, _)| at)
                .find(|at| {
                    let line_start = text[..*at].rfind('\n').map_or(0, |end| end + 1);
                    let line_end = text[*at..].find('\n').map_or(text.len(), |end| at + end);
                    super::super::name_offsets(&text[line_start..line_end], name, &RUST_MODE)
                        .any(|offset| line_start + offset == *at)
                })
                .unwrap_or(0);
            let query = XrefQuery {
                identifier: name.to_owned(),
                origin: origin.clone(),
                origin_line: text[..point].matches('\n').count() + 1,
                mode: &RUST_MODE,
                root: root.clone(),
                source: Some(Arc::clone(&source)),
                point: Some(point),
            };
            let mut times = Vec::new();
            let mut found = 0;
            for _ in 0..rounds {
                let started = std::time::Instant::now();
                let answer = DumbJump
                    .definitions(&query, &WorkerPermit::for_test())
                    .unwrap();
                times.push(started.elapsed());
                found = match answer {
                    Answer::Found(locations) => locations.len(),
                    _ => 0,
                };
            }
            times.sort();
            println!(
                "{name}: median {:?}, max {:?}, {found} found",
                times[times.len() / 2],
                times[times.len() - 1]
            );
        }
    }

    #[test]
    fn a_non_utf8_file_name_is_kept_as_bytes() {
        // "caf\xe9.rs" in base64.
        let line = r#"{"type":"match","data":{"path":{"bytes":"Y2Fm6S5ycw=="},"lines":{"text":"fn x() {}\n"},"line_number":1}}"#;
        let candidate = hit_from_json(line, Path::new("/repo"), "x", &RUST_MODE)
            .unwrap()
            .location;
        use std::os::unix::ffi::OsStrExt;
        assert_eq!(candidate.path.as_os_str().as_bytes(), b"/repo/caf\xe9.rs");
        assert_eq!(base64_decode("aGVsbG8=").unwrap(), b"hello");
    }
}
