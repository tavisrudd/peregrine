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
        PathBuf::from(std::env::var_os("HOME")?).join(rest)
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
        if path.contains("::") {
            return Err(
                "The link-string protocol cannot represent a BASE-DIRECTORY path containing ::"
                    .to_owned(),
            );
        }
        let (_, original, _) = parsed_file_target(&self.text).expect("authored file syntax");
        let start = original.as_ptr() as usize - self.text.as_ptr() as usize;
        Ok(format!(
            "{}{}{}",
            &self.text[..start],
            path,
            &self.text[start + original.len()..]
        ))
    }
}

#[cfg(test)]
mod target_tests {
    use super::*;
    #[test]
    fn typed_target_keeps_delimiters_in_directory_separate_from_selector() {
        let base = LinkDirectory::root("/project/base::named".into());
        let target = LinkTarget::new("file-rev:AbCd1234:item.org::id:chosen", Some(base));
        let permit = crate::worker::WorkerPermit::for_test();
        let file = target.resolved_file(&permit).unwrap().unwrap();
        assert_eq!(file.filename, Path::new("/project/base::named/item.org"));
        assert_eq!(file.revision.as_deref(), Some("AbCd1234"));
        assert_eq!(file.selector, "id:chosen");
        assert!(target
            .wire_text(&permit)
            .unwrap_err()
            .contains("cannot represent"));
        let plain = LinkTarget::new(
            "file-rev:AbCd1234:item.org::id:chosen",
            Some(LinkDirectory::root("/project/base".into())),
        );
        assert_eq!(
            plain.wire_text(&permit).unwrap(),
            "file-rev:AbCd1234:/project/base/item.org::id:chosen"
        );
    }
    #[test]
    fn deep_directory_recipes_resolve_and_drop_without_recursive_work() {
        let mut directory = LinkDirectory::root("/root".into());
        for _ in 0..20_000 {
            directory = LinkDirectory::child(directory, PathBuf::from("part/.."));
        }
        assert_eq!(
            directory
                .resolve(&crate::worker::WorkerPermit::for_test())
                .unwrap(),
            Path::new("/root")
        );
        drop(directory);
    }
}
