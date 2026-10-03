//! Immutable resource bytes shared by buffer interpretations.
//!
//! Mode-prepared documents and painted rows are separate from this source.
//! Line starts describe the loaded bytes, not a projection's coordinates.

use std::sync::Arc;

/// UTF-8 validity is decided once; text access never rescans a resource.
pub(crate) enum ResourceBytes {
    Text(String),
    Invalid {
        bytes: Vec<u8>,
        error: std::str::Utf8Error,
    },
}
impl ResourceBytes {
    pub(crate) fn new(bytes: Vec<u8>) -> Self {
        match String::from_utf8(bytes) {
            Ok(text) => Self::Text(text),
            Err(error) => Self::Invalid {
                error: error.utf8_error(),
                bytes: error.into_bytes(),
            },
        }
    }
    pub(crate) fn text(&self) -> Result<&str, std::str::Utf8Error> {
        match self {
            Self::Text(text) => Ok(text),
            Self::Invalid { error, .. } => Err(*error),
        }
    }
    #[cfg(test)]
    pub(crate) fn as_slice(&self) -> &[u8] {
        self
    }
}
impl std::ops::Deref for ResourceBytes {
    type Target = [u8];
    fn deref(&self) -> &Self::Target {
        match self {
            Self::Text(text) => text.as_bytes(),
            Self::Invalid { bytes, .. } => bytes,
        }
    }
}

pub(crate) struct ResourceData {
    pub(crate) bytes: Arc<ResourceBytes>,
    pub(crate) line_starts: Arc<Vec<usize>>,
    pub(crate) revision: Option<String>,
    pub(crate) modified: Option<std::time::SystemTime>,
    pub(crate) backing_path: Option<std::path::PathBuf>,
}

impl ResourceData {
    pub(crate) fn new(bytes: Vec<u8>, revision: Option<String>) -> Arc<Self> {
        Self::with_modified(bytes, revision, None, None)
    }
    pub(crate) fn from_file(
        bytes: Vec<u8>,
        revision: Option<String>,
        path: &std::path::Path,
    ) -> Arc<Self> {
        let modified = std::fs::metadata(path)
            .and_then(|metadata| metadata.modified())
            .ok();
        Self::with_modified(
            bytes,
            revision,
            modified,
            (!crate::paths::is_stdin_buffer(path)).then(|| path.to_owned()),
        )
    }
    /// Bytes and metadata validated together by a disk-loading worker.
    pub(crate) fn from_file_snapshot(
        bytes: Vec<u8>,
        path: &std::path::Path,
        modified: Option<std::time::SystemTime>,
    ) -> Arc<Self> {
        Self::with_modified(bytes, None, modified, Some(path.to_owned()))
    }
    fn with_modified(
        bytes: Vec<u8>,
        revision: Option<String>,
        modified: Option<std::time::SystemTime>,
        backing_path: Option<std::path::PathBuf>,
    ) -> Arc<Self> {
        let mut line_starts = Vec::new();
        if !bytes.is_empty() {
            line_starts.push(0);
            line_starts.extend(bytes.iter().enumerate().filter_map(|(index, byte)| {
                (*byte == b'\n' && index + 1 < bytes.len()).then_some(index + 1)
            }));
        }
        Arc::new(Self {
            bytes: Arc::new(ResourceBytes::new(bytes)),
            line_starts: Arc::new(line_starts),
            revision,
            modified,
            backing_path,
        })
    }

    pub(crate) fn display_bytes(&self) -> Arc<ResourceBytes> {
        if let Ok(text) = self.text() {
            match crate::input_safety::sanitize_text(std::borrow::Cow::Borrowed(text)) {
                std::borrow::Cow::Borrowed(_) => Arc::clone(&self.bytes),
                std::borrow::Cow::Owned(text) => Arc::new(ResourceBytes::new(text.into_bytes())),
            }
        } else {
            let mut bytes = self.bytes.to_vec();
            crate::input_safety::sanitize_bytes(&mut bytes);
            Arc::new(ResourceBytes::new(bytes))
        }
    }

    pub(crate) fn text(&self) -> Result<&str, std::str::Utf8Error> {
        self.bytes.text()
    }
}

/// A cheap view of mode-prepared text. Sections share backing storage.
#[derive(Clone)]
pub(crate) struct SharedText {
    backing: TextBacking,
    range: std::ops::Range<usize>,
}
#[derive(Clone)]
enum TextBacking {
    Resource(Arc<ResourceData>),
    Prepared(Arc<String>),
}

impl SharedText {
    /// The borrowed result still addresses the loaded resource; an owned mode
    /// projection moves its String without copying the text into another Arc.
    pub(crate) fn prepared(text: std::borrow::Cow<'_, str>, resource: Arc<ResourceData>) -> Self {
        match text {
            std::borrow::Cow::Owned(text) => text.into(),
            std::borrow::Cow::Borrowed(text) => {
                let start = (text.as_ptr() as usize).checked_sub(resource.bytes.as_ptr() as usize);
                match start.filter(|start| {
                    *start <= resource.bytes.len() && text.len() <= resource.bytes.len() - *start
                }) {
                    Some(start) => Self {
                        range: start..start + text.len(),
                        backing: TextBacking::Resource(resource),
                    },
                    None => text.into(),
                }
            }
        }
    }

    pub(crate) fn section(&self, range: std::ops::Range<usize>) -> Self {
        let _ = &self[range.clone()];
        Self {
            backing: self.backing.clone(),
            range: self.range.start + range.start..self.range.start + range.end,
        }
    }

    #[cfg(test)]
    pub(crate) fn shares_backing(&self, other: &Self) -> bool {
        match (&self.backing, &other.backing) {
            (TextBacking::Resource(a), TextBacking::Resource(b)) => Arc::ptr_eq(&a.bytes, &b.bytes),
            (TextBacking::Prepared(a), TextBacking::Prepared(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }
}
impl From<&str> for SharedText {
    fn from(text: &str) -> Self {
        text.to_owned().into()
    }
}
impl From<String> for SharedText {
    fn from(text: String) -> Self {
        Self {
            range: 0..text.len(),
            backing: TextBacking::Prepared(Arc::new(text)),
        }
    }
}
impl std::ops::Deref for SharedText {
    type Target = str;
    fn deref(&self) -> &Self::Target {
        let text = match &self.backing {
            TextBacking::Resource(resource) => {
                resource.text().expect("prepared resource text is UTF-8")
            }
            TextBacking::Prepared(text) => text.as_str(),
        };
        &text[self.range.clone()]
    }
}
impl AsRef<str> for SharedText {
    fn as_ref(&self) -> &str {
        self
    }
}
impl std::fmt::Display for SharedText {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(&**self, formatter)
    }
}
