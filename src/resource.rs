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

/// A file generation captured at the loading boundary. Identity detects
/// atomic replacement even when size and modification time are preserved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FileStamp {
    modified: Option<std::time::SystemTime>,
    length: u64,
    #[cfg(unix)]
    identity: (u64, u64, i64, i64),
}
impl FileStamp {
    pub(crate) fn from_metadata(metadata: &std::fs::Metadata) -> Self {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Self {
            modified: metadata.modified().ok(),
            length: metadata.len(),
            #[cfg(unix)]
            identity: (
                metadata.dev(),
                metadata.ino(),
                metadata.ctime(),
                metadata.ctime_nsec(),
            ),
        }
    }
}
/// The canonical logical path of an ordinary disk file, proved by the loading
/// worker against the descriptor it read (window plan,
/// =decision-resource-alias-identity=). Symlinked spellings share it; hard
/// links and renames do not. It is an address, not freshness: the
/// [`FileStamp`] still proves which bytes a snapshot holds.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct LocalIdentity(Arc<std::path::Path>);
impl LocalIdentity {
    pub(crate) fn new(canonical: std::path::PathBuf) -> Self {
        Self(canonical.into())
    }
    pub(crate) fn path(&self) -> &std::path::Path {
        &self.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DiskState {
    Present(FileStamp),
    Missing,
    Unreadable(std::io::ErrorKind),
}

/// Optional backend ownership for an immutable snapshot. UI queries are
/// nonblocking; currentness and retained readability are different facts.
pub(crate) trait SnapshotAuthority: Send + Sync {
    fn path(&self) -> &std::path::Path;
    fn matches(&self, path: &std::path::Path, pin: Option<&str>) -> bool;
    fn current(&self) -> Option<bool>;
    fn change(&self) -> Option<u64> {
        None
    }
    fn read(
        &self,
        permit: &crate::worker::WorkerPermit,
        fresh: bool,
    ) -> std::io::Result<Arc<ResourceData>>;
}
#[derive(Clone, Debug)]
pub(crate) struct OriginDescriptor {
    pub path: std::path::PathBuf,
    pub cwd: std::path::PathBuf,
    pub repository: Option<std::path::PathBuf>,
    pub link_repository: Option<std::path::PathBuf>,
}

impl OriginDescriptor {
    pub(crate) fn decode(value: &serde_json::Value) -> std::io::Result<Self> {
        let path = |key| -> std::io::Result<std::path::PathBuf> {
            let value = value[key]
                .as_str()
                .filter(|value| value.len() <= 8192)
                .ok_or_else(|| std::io::Error::other("invalid resource origin"))?;
            let path = std::path::PathBuf::from(value);
            if !path.is_absolute() {
                return Err(std::io::Error::other("origin paths must be absolute"));
            }
            Ok(path)
        };
        Ok(Self {
            path: path("path")?,
            cwd: path("cwd")?,
            link_repository: value
                .get("link_repository")
                .filter(|value| !value.is_null())
                .map(|_| path("link_repository"))
                .transpose()?,
            repository: value
                .get("repository")
                .filter(|value| !value.is_null())
                .map(|_| path("repository"))
                .transpose()?,
        })
    }
}

/// Default filesystem navigation policy for a resource. These paths provide no
/// source-position, editor or freshness authority.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NavigationContext {
    pub(crate) directory: std::path::PathBuf,
    pub(crate) project_root: Option<std::path::PathBuf>,
}

impl NavigationContext {
    pub(crate) fn decode(value: &serde_json::Value) -> std::io::Result<Self> {
        let path = |key| -> std::io::Result<std::path::PathBuf> {
            let value = value[key]
                .as_str()
                .filter(|value| !value.contains('\0') && value.len() <= 8192)
                .ok_or_else(|| std::io::Error::other("invalid resource navigation path"))?;
            let path = std::path::PathBuf::from(value);
            if !path.is_absolute() || crate::frontend::is_virtual(&path) {
                return Err(std::io::Error::other(
                    "navigation paths must be absolute filesystem paths",
                ));
            }
            Ok(path)
        };
        Ok(Self {
            directory: path("directory")?,
            project_root: value
                .get("project_root")
                .filter(|value| !value.is_null())
                .map(|_| path("project_root"))
                .transpose()?,
        })
    }

    pub(crate) fn search_root(&self) -> &std::path::Path {
        self.project_root.as_deref().unwrap_or(&self.directory)
    }
}

pub(crate) struct ResourceData {
    pub(crate) bytes: Arc<ResourceBytes>,
    pub(crate) line_starts: Arc<Vec<usize>>,
    pub(crate) revision: Option<String>,
    /// Backend-published version of these bytes, distinct from a requested pin.
    pub(crate) version: Option<Arc<str>>,
    pub(crate) authority: Option<Arc<dyn SnapshotAuthority>>,
    pub(crate) origin: Option<Arc<OriginDescriptor>>,
    pub(crate) navigation: Option<Arc<NavigationContext>>,
    pub(crate) mime: Option<Arc<str>>,
    pub(crate) name: Option<Arc<str>>,
    pub(crate) modified: Option<std::time::SystemTime>,
    pub(crate) backing_path: Option<std::path::PathBuf>,
    pub(crate) file_stamp: Option<FileStamp>,
    /// Present only on worker-proved ordinary disk snapshots.
    pub(crate) identity: Option<LocalIdentity>,
    pub(crate) producer: Option<Arc<crate::producer::Context>>,
    stale: std::sync::atomic::AtomicBool,
    observed: std::sync::Mutex<Option<DiskState>>,
}

impl ResourceData {
    /// Worker-only retained-file admission. A different spelling must prove
    /// the same canonical identity and generation through the loader. A missing
    /// complete snapshot remains readable only through its original spelling;
    /// other failures and changed generations require an ordinary open.
    pub(crate) fn retained_file_is_usable(
        &self,
        path: &std::path::Path,
        revision: Option<&str>,
        allow_missing: bool,
        permit: &crate::worker::WorkerPermit,
    ) -> bool {
        if permit.check().is_err() {
            return false;
        }
        if let Some(authority) = &self.authority {
            return authority.matches(path, revision) && authority.current() != Some(false);
        }
        if self.revision.as_deref() != revision {
            return false;
        }
        if crate::paths::is_stdin_buffer(path) && self.backing_path.is_none() {
            return true;
        }
        if self.backing_path.as_deref() != Some(path) {
            return self.revision.is_none()
                && self
                    .identity
                    .as_ref()
                    .zip(self.file_stamp.as_ref())
                    .is_some_and(|(identity, stamp)| {
                        crate::loading::retained_alias_matches(path, identity, stamp, permit)
                    });
        }
        if revision.is_some() {
            return true;
        }
        match std::fs::metadata(path) {
            Ok(metadata) => self.file_stamp.as_ref() == Some(&FileStamp::from_metadata(&metadata)),
            Err(error) => allow_missing && error.kind() == std::io::ErrorKind::NotFound,
        }
    }

    /// Physical coordinates of a validated UTF-8 boundary. EOF after a newline
    /// is the start of the following physical line, even without a display row.
    pub(crate) fn line_column(&self, byte: usize) -> Option<(usize, usize)> {
        let text = self.text().ok()?;
        if byte > text.len() || !text.is_char_boundary(byte) {
            return None;
        }
        let index = self
            .line_starts
            .partition_point(|start| *start <= byte)
            .saturating_sub(1);
        if byte == text.len() && text.ends_with('\n') {
            return Some((index + 2, 1));
        }
        let start = self.line_starts.get(index).copied().unwrap_or(0);
        Some((index + 1, text[start..byte].chars().count() + 1))
    }
    /// Clamp one-based physical Unicode-scalar coordinates to a source byte.
    /// CRLF terminators are outside the editable text of their line.
    #[cfg(test)]
    pub(crate) fn byte_at_line_column(&self, line: usize, column: usize) -> Option<usize> {
        self.line_column_at(line, column, || Ok(()))
            .ok()
            .flatten()
            .map(|(byte, _, _)| byte)
    }
    /// The same inverse with worker cancellation; returns the clamped byte and
    /// physical coordinates in one scan, including the virtual EOF line.
    pub(crate) fn checked_line_column(
        &self,
        line: usize,
        column: usize,
        permit: &crate::worker::WorkerPermit,
    ) -> Result<Option<(usize, usize, usize)>, String> {
        self.line_column_at(line, column, || permit.check())
    }
    fn line_column_at(
        &self,
        line: usize,
        column: usize,
        mut check: impl FnMut() -> Result<(), String>,
    ) -> Result<Option<(usize, usize, usize)>, String> {
        check()?;
        let Ok(text) = self.text() else {
            return Ok(None);
        };
        let last_line = self.line_starts.len() + usize::from(text.ends_with('\n'));
        let line = line.max(1).min(last_line.max(1));
        let start = self
            .line_starts
            .get(line - 1)
            .copied()
            .unwrap_or(text.len());
        let end = self
            .line_starts
            .get(line)
            .map_or(text.len(), |next| next.saturating_sub(1));
        let end = if end > start && text.as_bytes()[end - 1] == b'\r' {
            end - 1
        } else {
            end
        };
        let wanted = column.max(1) - 1;
        let mut chars = 0;
        for (offset, _) in text[start..end].char_indices() {
            if chars % 1024 == 0 {
                check()?;
            }
            if chars == wanted {
                return Ok(Some((start + offset, line, chars + 1)));
            }
            chars += 1;
        }
        Ok(Some((end, line, chars + 1)))
    }
    pub(crate) fn new(bytes: Vec<u8>, revision: Option<String>) -> Arc<Self> {
        Self::with_stamp(bytes, revision, None, None)
    }
    /// A controller snapshot has no filesystem or stdin provenance. Its
    /// requested pin remains the resource key; the published version is a fact.
    pub(crate) fn from_backend(
        bytes: Vec<u8>,
        requested: Option<String>,
        version: Arc<str>,
    ) -> Arc<Self> {
        let mut resource = Self::new(bytes, requested);
        Arc::get_mut(&mut resource).expect("new resource").version = Some(version);
        resource
    }

    pub(crate) fn from_file(
        bytes: Vec<u8>,
        revision: Option<String>,
        path: &std::path::Path,
    ) -> Arc<Self> {
        let stamp = std::fs::metadata(path)
            .ok()
            .map(|metadata| FileStamp::from_metadata(&metadata));
        let mut resource = Self::with_stamp(
            bytes,
            revision,
            stamp,
            (!crate::paths::is_stdin_buffer(path)).then(|| path.to_owned()),
        );
        Arc::get_mut(&mut resource).expect("new resource").producer =
            crate::paths::stdin_context(path);
        resource
    }
    /// Bytes and metadata validated together by a disk-loading worker.
    pub(crate) fn from_file_snapshot(
        bytes: Vec<u8>,
        path: &std::path::Path,
        stamp: FileStamp,
    ) -> Arc<Self> {
        Self::with_stamp(bytes, None, Some(stamp), Some(path.to_owned()))
    }
    fn with_stamp(
        bytes: Vec<u8>,
        revision: Option<String>,
        file_stamp: Option<FileStamp>,
        backing_path: Option<std::path::PathBuf>,
    ) -> Arc<Self> {
        let line_starts = line_starts(&bytes);
        Arc::new(Self {
            bytes: Arc::new(ResourceBytes::new(bytes)),
            line_starts: Arc::new(line_starts),
            revision,
            version: None,
            authority: None,
            origin: None,
            navigation: None,
            mime: None,
            name: None,
            modified: file_stamp.as_ref().and_then(|stamp| stamp.modified),
            observed: std::sync::Mutex::new(file_stamp.clone().map(DiskState::Present)),
            file_stamp,
            identity: None,
            backing_path,
            producer: None,
            stale: std::sync::atomic::AtomicBool::new(false),
        })
    }

    /// Known source support, independent of file existence or permissions.
    pub(crate) fn can_reload(&self) -> bool {
        self.authority.is_some() || (self.backing_path.is_some() && self.revision.is_none())
    }
    pub(crate) fn has_physical_origin(&self) -> bool {
        self.authority.is_none() || self.origin.is_some()
    }

    pub(crate) fn stale(&self) -> bool {
        self.stale.load(std::sync::atomic::Ordering::Relaxed)
    }
    /// UI publication of a visible observation. Freshness is sticky for this
    /// loaded snapshot; only loading a new resource supplies a fresh baseline.
    pub(crate) fn observe_disk(&self, state: &DiskState) -> bool {
        let mut observed = self
            .observed
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if observed.as_ref() == Some(state) {
            return false;
        }
        *observed = Some(state.clone());
        if !matches!(state, DiskState::Present(stamp) if self.file_stamp.as_ref() == Some(stamp)) {
            self.stale.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        self.stale()
    }

    pub(crate) fn display_bytes(&self) -> Arc<ResourceBytes> {
        if let Ok(text) = self.text() {
            match pere_text::sanitize_text(std::borrow::Cow::Borrowed(text)) {
                std::borrow::Cow::Borrowed(_) => Arc::clone(&self.bytes),
                std::borrow::Cow::Owned(text) => Arc::new(ResourceBytes::new(text.into_bytes())),
            }
        } else {
            let mut bytes = self.bytes.to_vec();
            pere_text::sanitize_bytes(&mut bytes);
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

#[cfg(test)]
mod coordinate_tests;

#[cfg(test)]
mod action_support_tests;

#[cfg(test)]
mod navigation_tests;

/// The byte offset of each line's start: zero, then the byte after each
/// newline that is not the last byte. Empty text has no lines.
pub(crate) fn line_starts(bytes: &[u8]) -> Vec<usize> {
    if bytes.is_empty() {
        return Vec::new();
    }
    std::iter::once(0)
        .chain(
            memchr::memchr_iter(b'\n', bytes)
                .map(|index| index + 1)
                .filter(|start| *start < bytes.len()),
        )
        .collect()
}

#[cfg(test)]
mod tests;
