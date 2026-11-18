//! Shared text boundaries for popup commands, path seeds and pane insertion.
use crate::session_result::{Intent, Selection, SessionResult};
use std::path::{Path, PathBuf};
use unicode_width::UnicodeWidthStr;

pub(super) fn quote(word: &str) -> String {
    if !word.is_empty()
        && word
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_@%+=:,./-".contains(&byte))
    {
        word.to_owned()
    } else {
        format!("'{}'", word.replace('\'', "'\"'\"'"))
    }
}

pub(super) fn text_before(line: &str, columns: usize) -> Result<&str, String> {
    let mut end = 0;
    let mut width = 0;
    for (start, ch) in line.char_indices() {
        if ch.is_control() {
            return Err("unsupported control character in pane line".to_owned());
        }
        let next = start + ch.len_utf8();
        let next_width = line[..next].width();
        if next_width > columns {
            break;
        }
        end = next;
        width = next_width;
    }
    Ok(if width == columns { &line[..end] } else { "" })
}

pub(super) fn path_token(before: &str) -> &str {
    let start = before
        .char_indices()
        .rev()
        .find(|(_, ch)| !ch.is_alphanumeric() && !"_/$~.@:{}+-".contains(*ch))
        .map_or_default(|(start, ch)| start + ch.len_utf8());
    let token = &before[start..];
    if token.starts_with('-') { "" } else { token }
}

#[cfg(all(target_os = "wasi", target_vendor = "wasmer"))]
fn user_home(user: &str) -> Option<String> {
    // The browser sandbox has a HOME but no host account database.
    user.is_empty()
        .then(|| std::env::var("HOME").ok())
        .flatten()
}

#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
fn user_home(user: &str) -> Option<String> {
    if user.is_empty() {
        return std::env::var("HOME").ok();
    }
    crate::paths::passwd_home_by_name(user)?
        .to_str()
        .map(str::to_owned)
}

pub(super) fn expanded_seed(token: &str) -> String {
    let token = token.trim_prefix('@');
    let token = token.trim_prefix("file://");
    let mut seed = token.to_owned();
    if let Some(tail) = token.strip_prefix('~') {
        let (user, suffix) = tail
            .split_once('/')
            .map_or((tail, ""), |(user, _)| (user, &tail[user.len()..]));
        if let Some(home) = user_home(user) {
            seed = format!("{home}{suffix}");
        }
    }
    let mut expanded = String::new();
    let mut rest = seed.as_str();
    while let Some(start) = rest.find('$') {
        expanded.push_str(&rest[..start]);
        rest = &rest[start..];
        let (name, end) = if let Some(after_prefix) = rest.strip_prefix("${") {
            match after_prefix.find('}') {
                Some(end) => (
                    &after_prefix[..end],
                    rest.len() - after_prefix.len() + end + 1,
                ),
                None => {
                    expanded.push_str(rest);
                    return expanded;
                }
            }
        } else {
            let end = rest[1..]
                .find(|ch: char| !ch.is_ascii_alphanumeric() && ch != '_')
                .map_or(rest.len(), |end| end + 1);
            (&rest[1..end], end)
        };
        expanded.push_str(&std::env::var(name).unwrap_or_else(|_| rest[..end].to_owned()));
        rest = &rest[end..];
    }
    expanded.push_str(rest);
    expanded
}

/// What the popup session opens for the word before the cursor.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Seed {
    /// A `file:line[:column]` word naming an existing file: the session opens
    /// that file at that position, as `pere FILE:LINE[:COLUMN]` does.
    Location(crate::navigation_target::PathLocation),
    /// Any other word: the listing on `root`, filtered by `query`.
    Listing { root: PathBuf, query: String },
}

/// The session seed for `token`, resolved against `cwd`. A location wins only
/// where `pere FILE:LINE` would read one (an existing complete filename such
/// as `notes:3` stays a listing seed).
pub(super) fn seed(cwd: &Path, token: &str) -> Seed {
    let expanded = expanded_seed(token);
    if expanded.contains(':')
        && let Some(location) = crate::navigation_target::path_location(&cwd.join(&expanded))
    {
        return Seed::Location(location);
    }
    let (root, query) = picker_seed(cwd, token);
    Seed::Listing { root, query }
}

fn picker_seed(cwd: &Path, token: &str) -> (PathBuf, String) {
    let seed = expanded_seed(token);
    if !seed.contains('/') {
        return (cwd.to_owned(), seed);
    }
    let path = cwd.join(&seed);
    // dirname of a trailing separator is that directory itself. Path::parent
    // drops trailing separators first, which would incorrectly search its parent.
    let raw = path.to_string_lossy();
    let end = raw.rfind('/').expect("a directory component was supplied");
    let initial = Path::new(if end == 0 { "/" } else { &raw[..end] });
    let mut directory = Some(initial);
    while let Some(parent) = directory {
        if parent.is_dir() {
            let prefix = parent.to_string_lossy();
            let skip = prefix.trim_end_matches('/').len() + 1;
            return (parent.to_owned(), raw[skip..].to_owned());
        }
        directory = parent.parent();
    }
    (cwd.to_owned(), seed)
}

/// The words a session result inserts, in selection order, or `None` when it
/// inserts nothing: a cancel, or no selection. A `cd` exit inserts what a
/// quit does; the session's directory is never inserted (Tavis, 2026-11-18:
/// changing directory is not something the popup is used for).
pub(super) fn result_words(
    result: &SessionResult,
    cwd: &str,
    at: bool,
) -> Result<Option<String>, String> {
    if result.intent == Intent::Cancel {
        return Ok(None);
    }
    let words: Vec<&Selection> = result.selections.iter().collect();
    if words.is_empty() {
        return Ok(None);
    }
    paste_words(&words, cwd, at).map(Some)
}

/// Shell-quoted words for `selections`, each followed by a space. Paths under
/// `cwd` are relative to it (`cwd` itself is `.`); others stay absolute.
pub(super) fn paste_words(
    selections: &[&Selection],
    cwd: &str,
    at: bool,
) -> Result<String, String> {
    if selections.is_empty() || selections.len() > 4096 {
        return Err("session result needs a bounded nonempty batch".to_owned());
    }
    let cwd = cwd.trim_end_matches('/');
    let prefix = format!("{cwd}/");
    let mut payload = String::new();
    for selection in selections {
        let (path, position) = match selection {
            Selection::File(path) | Selection::Directory(path) => (path, None),
            Selection::Location {
                path, line, column, ..
            } => (path, Some((line, column))),
        };
        let raw = path.to_str().ok_or("pane insertion requires UTF-8 paths")?;
        if !raw.starts_with('/') || raw.chars().any(char::is_control) {
            return Err(
                "pane insertion requires absolute paths without control characters".to_owned(),
            );
        }
        let path = if raw.trim_end_matches('/') == cwd {
            "."
        } else {
            raw.trim_prefix(&prefix)
        };
        let mut word = if path.starts_with('-') {
            format!("./{path}")
        } else {
            path.to_owned()
        };
        if let Some((line, column)) = position {
            word.push_str(&format!(":{line}:{column}"));
        }
        if at {
            word.insert(0, '@');
        }
        payload.push_str(&quote(&word));
        payload.push(' ');
        if payload.len() > 32768 {
            return Err("pane insertion exceeds 32 KiB".to_owned());
        }
    }
    Ok(payload)
}

#[cfg(test)]
mod tests;
