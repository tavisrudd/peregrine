//! Shared text boundaries for popup commands, path seeds and pane insertion.
use crate::pick::PickResult;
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
        .map_or(0, |(start, ch)| start + ch.len_utf8());
    let token = &before[start..];
    if token.starts_with('-') {
        ""
    } else {
        token
    }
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
    let name = std::ffi::CString::new(user).ok()?;
    let mut storage = vec![0u8; 64 * 1024];
    let mut entry = std::mem::MaybeUninit::<libc::passwd>::uninit();
    let mut found = std::ptr::null_mut();
    // getpwnam_r writes only into the supplied entry and live scratch buffer.
    // The returned directory is copied before either storage owner is dropped.
    unsafe {
        if libc::getpwnam_r(
            name.as_ptr(),
            entry.as_mut_ptr(),
            storage.as_mut_ptr().cast(),
            storage.len(),
            &mut found,
        ) != 0
            || found.is_null()
        {
            return None;
        }
        Some(
            std::ffi::CStr::from_ptr((*found).pw_dir)
                .to_str()
                .ok()?
                .to_owned(),
        )
    }
}

pub(super) fn expanded_seed(token: &str) -> String {
    let token = token.strip_prefix('@').unwrap_or(token);
    let token = token.strip_prefix("file://").unwrap_or(token);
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
        let (name, end) = if rest.starts_with("${") {
            match rest.find('}') {
                Some(end) => (&rest[2..end], end + 1),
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

pub(super) fn picker_seed(cwd: &Path, token: &str) -> (PathBuf, String) {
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

pub(super) fn paste_words(results: &[PickResult], cwd: &str, at: bool) -> Result<String, String> {
    if results.is_empty() || results.len() > 4096 {
        return Err("picker output needs a bounded nonempty result batch".to_owned());
    }
    let prefix = format!("{}/", cwd.trim_end_matches('/'));
    let mut payload = String::new();
    for result in results {
        let raw = result
            .path()
            .to_str()
            .ok_or("pane insertion requires UTF-8 paths")?;
        if !raw.starts_with('/') || raw.chars().any(char::is_control) {
            return Err(
                "pane insertion requires absolute paths without control characters".to_owned(),
            );
        }
        let path = raw.strip_prefix(&prefix).unwrap_or(raw);
        let mut word = if path.starts_with('-') {
            format!("./{path}")
        } else {
            path.to_owned()
        };
        if let PickResult::Location { line, column, .. } = result {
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
mod tests {
    use super::*;
    #[test]
    fn unicode_columns_and_boundary_follow_painted_cells() {
        for line in ["界 ❯ src/cli", "👩‍💻 ❯ src/cli"] {
            assert_eq!(path_token(text_before(line, 12).unwrap()), "src/cli");
        }
        assert_eq!(text_before("prompt", 9).unwrap(), "");
        assert_eq!(path_token("cmd --flag"), "");
        assert_eq!(path_token("cmd $ROOT/src/cli"), "$ROOT/src/cli");
        assert_eq!(expanded_seed("file:///tmp/a.rs:12"), "/tmp/a.rs:12");
        assert_eq!(expanded_seed("$(touch bad)"), "$(touch bad)");
    }
    #[test]
    fn complete_words_quote_shell_text_and_preserve_coordinates() {
        let results = [
            PickResult::File {
                path: "/cwd/a'b $(bad)".into(),
            },
            PickResult::Location {
                path: "/cwd/-x.rs".into(),
                line: 12,
                column: 3,
                byte: 0,
            },
        ];
        assert_eq!(
            paste_words(&results, "/cwd", false).unwrap(),
            "'a'\"'\"'b $(bad)' ./-x.rs:12:3 "
        );
        assert_eq!(
            paste_words(&results[1..], "/cwd", true).unwrap(),
            "@./-x.rs:12:3 "
        );
        for path in [
            "/cwd/a\nb".to_owned(),
            format!("/cwd/{}", "a".repeat(32768)),
        ] {
            assert!(paste_words(&[PickResult::File { path: path.into() }], "/cwd", false).is_err());
        }
    }
    #[test]
    fn trailing_separator_and_location_seeds_keep_the_explicit_root() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("src")).unwrap();
        assert_eq!(
            picker_seed(root.path(), "src/"),
            (root.path().join("src"), String::new())
        );
        assert_eq!(
            picker_seed(root.path(), "src/a.rs:12"),
            (root.path().join("src"), "a.rs:12".to_owned())
        );
    }
}
