//! Shared file-link syntax and lexical path spelling.

use std::path::{Component, Path, PathBuf};

pub(crate) fn normalize_path(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

pub(crate) fn parsed_file_target(target: &str) -> Option<(Option<String>, &str, &str)> {
    let (revision, file) = if let Some(rest) = target.strip_prefix("file-rev:") {
        let (revision, file) = rest.split_once(':')?;
        if revision.len() < 4 || !revision.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        (Some(revision.to_owned()), file)
    } else {
        (None, target.strip_prefix("file:")?)
    };
    let (filename, search) = file.split_once("::").unwrap_or((file, ""));
    if filename.is_empty() {
        return None;
    }
    Some((revision, filename, search))
}

pub(crate) fn map_path(base: &Path, value: &str) -> Option<PathBuf> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    let path = if let Some(rest) = value.strip_prefix("~/") {
        PathBuf::from(std::env::var_os("HOME")?).join(rest)
    } else if Path::new(value).is_absolute() {
        PathBuf::from(value)
    } else {
        base.join(value)
    };
    Some(normalize_path(&path))
}

/// Rewrite only the filename, retaining revision and selector spelling exactly.
pub(crate) fn with_directory(target: &str, directory: &Path) -> Result<String, String> {
    let Some((_, filename, _)) = parsed_file_target(target) else {
        return Ok(target.to_owned());
    };
    let path = normalize_path(&directory.join(filename));
    let path = path
        .to_str()
        .ok_or("BASE-DIRECTORY target is not valid UTF-8")?;
    let start = filename.as_ptr() as usize - target.as_ptr() as usize;
    Ok(format!(
        "{}{}{}",
        &target[..start],
        path,
        &target[start + filename.len()..]
    ))
}
