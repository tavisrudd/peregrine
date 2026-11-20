//! Shared file-link syntax and lexical path spelling.

use std::path::{Component, Path, PathBuf};

pub(crate) fn org_link_close(text: &str) -> Option<usize> {
    let mut close = text.find("]]")?;
    while text.as_bytes().get(close + 2) == Some(&b']') {
        close += 1;
    }
    Some(close)
}

/// Byte length of the bare `http://` or `https://` URL that starts `text`,
/// if one does. The URL ends at whitespace or one of `<>"|\``; trailing
/// sentence punctuation, a closing `*/` and closing brackets without an
/// opening one inside the URL are not part of it (`(see https://x.org/a).`).
pub(crate) fn bare_url_len(text: &str) -> Option<usize> {
    bare_url_len_with_work(text, |_| {})
}

// The observer measures scan work in regressions; normal rendering erases it.
fn bare_url_len_with_work(text: &str, mut visited: impl FnMut(usize)) -> Option<usize> {
    let rest = text
        .strip_prefix("https://")
        .or_else(|| text.strip_prefix("http://"))?;
    let scheme = text.len() - rest.len();
    let mut end = rest
        .find(|ch: char| {
            visited(ch.len_utf8());
            ch.is_whitespace() || matches!(ch, '<' | '>' | '"' | '|' | '`')
        })
        .map_or(text.len(), |at| scheme + at);
    let mut balances = None;
    loop {
        visited(1);
        let last = text.as_bytes()[end - 1];
        let trim = match last {
            b'/' => {
                visited(1);
                if text.as_bytes().get(end - 2) != Some(&b'*') {
                    break;
                }
                2
            }
            b'.' | b',' | b';' | b':' | b'!' | b'?' | b'\'' | b'*' => 1,
            b')' | b']' | b'}' => {
                // Count once, only if trimming reaches a bracket. Punctuation
                // and */ never change these totals; removed closers do.
                let balance = balances.get_or_insert_with(|| {
                    visited(end);
                    let mut balance = [0isize; 3];
                    for byte in text[..end].bytes() {
                        match byte {
                            b'(' => balance[0] -= 1,
                            b')' => balance[0] += 1,
                            b'[' => balance[1] -= 1,
                            b']' => balance[1] += 1,
                            b'{' => balance[2] -= 1,
                            b'}' => balance[2] += 1,
                            _ => {}
                        }
                    }
                    balance
                });
                let kind = match last {
                    b')' => 0,
                    b']' => 1,
                    _ => 2,
                };
                if balance[kind] <= 0 {
                    break;
                }
                balance[kind] -= 1;
                1
            }
            _ => break,
        };
        end -= trim;
    }
    (end > scheme).then_some(end)
}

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

pub(crate) fn filename_representable(filename: &str) -> bool {
    !filename.contains("::")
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

/// A `file:` or `file-rev:` link whose file is absolute or home-relative, so
/// it resolves without the source's directory or a provider namespace.
pub(crate) fn is_absolute_file_link(target: &str) -> bool {
    parsed_file_target(target).is_some_and(|(_, filename, _)| {
        Path::new(filename).is_absolute() || filename.starts_with("~/")
    })
}

pub(crate) fn map_path(base: &Path, value: &str) -> Option<PathBuf> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    let path = if let Some(rest) = value.strip_prefix("~/") {
        crate::paths::home_dir()?.join(rest)
    } else if Path::new(value).is_absolute() {
        PathBuf::from(value)
    } else {
        base.join(value)
    };
    Some(normalize_path(&path))
}

/// Shared lexical directory composition, cancellable during cold preparation or resolution.
pub(crate) fn join_directory(
    base: &Path,
    value: &Path,
    check: &mut impl FnMut() -> Result<(), String>,
) -> Result<PathBuf, String> {
    let mut normalized = PathBuf::new();
    let parts = if value.is_absolute() {
        PathBuf::from(value)
    } else {
        base.join(value)
    };
    for part in parts.components() {
        check()?;
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    check()?;
    Ok(normalized)
}

/// Persistent cold directory recipe. Equality is preparation identity, so
/// selection caches never walk parent chains or flatten paths on the UI.
#[derive(Debug)]
pub(crate) struct LinkDirectory {
    parent: Option<std::sync::Arc<Self>>,
    value: PathBuf,
}
impl PartialEq for LinkDirectory {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other)
    }
}
impl Eq for LinkDirectory {}
impl LinkDirectory {
    pub(crate) fn root(path: PathBuf) -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self {
            parent: None,
            value: path,
        })
    }
    pub(crate) fn child(parent: std::sync::Arc<Self>, path: PathBuf) -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self {
            parent: Some(parent),
            value: path,
        })
    }
    /// This recipe anchored on `to` instead of the resource directory `from`
    /// it was prepared against, or `None` when its root is another directory.
    fn rebased(&self, from: &Path, to: &Path) -> Option<std::sync::Arc<Self>> {
        match &self.parent {
            None => (self.value == from).then(|| Self::root(to.to_owned())),
            Some(parent) => Some(Self::child(parent.rebased(from, to)?, self.value.clone())),
        }
    }
    pub(crate) fn resolve(&self, permit: &crate::worker::WorkerPermit) -> Result<PathBuf, String> {
        let mut parts = Vec::new();
        let mut current = Some(self);
        while let Some(directory) = current {
            permit.check()?;
            parts.push(directory.value.as_path());
            current = directory.parent.as_deref();
        }
        let mut output = PathBuf::new();
        for path in parts.into_iter().rev() {
            for part in path.components() {
                permit.check()?;
                match part {
                    Component::CurDir => {}
                    Component::ParentDir => {
                        output.pop();
                    }
                    Component::RootDir => {
                        output.clear();
                        output.push(part.as_os_str());
                    }
                    other => output.push(other.as_os_str()),
                }
            }
        }
        permit.check()?;
        Ok(output)
    }
}
impl Drop for LinkDirectory {
    fn drop(&mut self) {
        let mut parent = self.parent.take();
        while let Some(shared) = parent {
            match std::sync::Arc::try_unwrap(shared) {
                Ok(mut unique) => parent = unique.parent.take(),
                Err(_) => break,
            }
        }
    }
}

/// A parsed authored target. Prepared bases are immutable facts; joining belongs
/// to the worker that owns resolution, never to UI selection or its cache.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LinkTarget {
    text: String,
    file: Option<FileTarget>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FileTarget {
    revision: Option<String>,
    filename: String,
    selector: String,
    base: Option<std::sync::Arc<LinkDirectory>>,
}

pub(crate) struct ResolvedFileTarget {
    pub(crate) revision: Option<String>,
    pub(crate) filename: PathBuf,
    pub(crate) selector: String,
}

impl LinkTarget {
    pub(crate) fn new(text: &str, base: Option<std::sync::Arc<LinkDirectory>>) -> Self {
        let file = parsed_file_target(text).map(|(revision, filename, selector)| FileTarget {
            revision,
            filename: filename.to_owned(),
            selector: selector.to_owned(),
            base,
        });
        Self {
            text: text.to_owned(),
            file,
        }
    }
    pub(crate) fn text(&self) -> &str {
        &self.text
    }
    pub(crate) fn has_base(&self) -> bool {
        self.file.as_ref().is_some_and(|file| file.base.is_some())
    }
    /// Re-anchor a relative authored base prepared against directory `from`
    /// on `to`, the directory of the spelling a window visits (window plan,
    /// =decision-resource-alias-identity=). Other bases are unchanged.
    pub(crate) fn rebase(&mut self, from: &Path, to: &Path) {
        if let Some(file) = &mut self.file
            && let Some(base) = file.base.as_ref().and_then(|base| base.rebased(from, to))
        {
            file.base = Some(base);
        }
    }
    pub(crate) fn resolved_file(
        &self,
        permit: &crate::worker::WorkerPermit,
    ) -> Result<Option<ResolvedFileTarget>, String> {
        permit.check()?;
        let Some(file) = &self.file else {
            return Ok(None);
        };
        let filename = match &file.base {
            Some(base) => {
                let base = base.resolve(permit)?;
                join_directory(&base, Path::new(&file.filename), &mut || permit.check())?
            }
            None => PathBuf::from(&file.filename),
        };
        permit.check()?;
        Ok(Some(ResolvedFileTarget {
            revision: file.revision.clone(),
            filename,
            selector: file.selector.clone(),
        }))
    }
    /// The existing provider/editor protocol carries one link string. Refuse
    /// paths its grammar cannot represent rather than silently changing targets.
    pub(crate) fn wire_text(&self, permit: &crate::worker::WorkerPermit) -> Result<String, String> {
        if !self.has_base() {
            permit.check()?;
            return Ok(self.text.clone());
        }
        let file = self.resolved_file(permit)?.expect("authored file target");
        let path = file
            .filename
            .to_str()
            .ok_or("BASE-DIRECTORY target is not valid UTF-8")?;
        if !filename_representable(path) {
            return Err(
                "The link-string protocol cannot represent a BASE-DIRECTORY path containing ::"
                    .to_owned(),
            );
        }
        let (_, original, _) = parsed_file_target(&self.text).expect("authored file syntax");
        let start = pere_text::checked_substr_range(
            &self.text,
            original,
            "original borrows from link text",
        )
        .start;
        Ok(format!(
            "{}{}{}",
            &self.text[..start],
            path,
            &self.text[start + original.len()..]
        ))
    }
}

#[cfg(test)]
mod target_tests;

#[cfg(test)]
mod tests;
