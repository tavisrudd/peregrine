//! Immutable resource loading envelope shared by interactive and headless
//! consumers. Mode selection consumes supplied metadata only at this boundary.
use crate::frontend::{self, is_virtual};
use crate::paths::is_stdin_buffer;
use crate::{resource::ResourceData, worker::WorkerPermit};
use pere_core::mode::{Catalog, MajorMode};
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
};

/// The mode of a resource: its provider's MIME type, else its content.
pub(crate) fn mode_for_resource_in(
    catalog: &Catalog,
    path: &Path,
    resource: &ResourceData,
) -> io::Result<&'static MajorMode> {
    if let Some(mime) = &resource.mime {
        catalog.mode_for_type(mime).map_err(io::Error::other)
    } else {
        Ok(catalog.mode_for_content(path, &resource.bytes))
    }
}

/// Restore the loader's interpretation of the accepted bytes and metadata.
/// No filesystem read is needed when toggling a retained resource.
pub(crate) fn toggled_mode_for_resource(
    catalog: &Catalog,
    current: &'static MajorMode,
    path: &Path,
    resource: Option<&ResourceData>,
) -> io::Result<&'static MajorMode> {
    if current == catalog.fallback() {
        resource.map_or_else(
            || Ok(catalog.mode_for(path)),
            |resource| mode_for_resource_in(catalog, path, resource),
        )
    } else {
        Ok(catalog.fallback())
    }
}

/// A special buffer's text as a tool produced it: the plain text, and the
/// tool's styled rows of it when it styles them.
pub(crate) struct LoadedText {
    pub(crate) plain: Vec<u8>,
    pub(crate) styled: Option<Vec<String>>,
}

/// Failures produced by snapshot validation; other I/O errors have no tag.
#[derive(Debug)]
pub(crate) enum SnapshotError {
    TooLarge,
    NotRegular(String),
    Changed,
}

impl std::fmt::Display for SnapshotError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooLarge => f.write_str("File exceeds snapshot byte limit"),
            Self::NotRegular(message) => f.write_str(message),
            Self::Changed => f.write_str("File changed while loading; try C-l again"),
        }
    }
}
impl std::error::Error for SnapshotError {}

pub(crate) fn snapshot_error(error: &io::Error) -> Option<&SnapshotError> {
    error.get_ref()?.downcast_ref()
}

/// Capture ordinary disk text and the generation that supplied it. The
/// opened descriptor, its final state and the path must all name one file
/// generation before bytes can be published.
pub(crate) fn read_file_snapshot(
    path: &Path,
    permit: &WorkerPermit,
) -> io::Result<Arc<ResourceData>> {
    read_file_snapshot_after(path, permit, Identity::Prove, read_raw_checked, || {})
}

/// Capture one coherent regular-file generation without retaining more than
/// `max_bytes`. The limit is checked during reading, including growing files.
pub(crate) fn read_file_snapshot_bounded(
    path: &Path,
    permit: &WorkerPermit,
    max_bytes: usize,
) -> io::Result<Arc<ResourceData>> {
    read_file_snapshot_after(
        path,
        permit,
        Identity::Skip,
        |file, permit| read_raw_checked_bounded(file, permit, Some(max_bytes)),
        || {},
    )
}

/// A bounded metadata prefix, not authority for a complete resource snapshot.
/// A matching cached stamp skips the read. All file operations stay on the
/// caller's worker; held hovers intentionally retain their accepted result.
pub(crate) struct FilePrefix {
    pub stamp: crate::resource::FileStamp,
    pub bytes: Option<Vec<u8>>,
}

pub(crate) fn read_file_prefix(
    path: &Path,
    permit: &WorkerPermit,
    max_bytes: usize,
    max_lines: usize,
    cached: Option<&crate::resource::FileStamp>,
) -> io::Result<FilePrefix> {
    use io::Read;
    permit.check().map_err(io::Error::other)?;
    let mut file = open_candidate(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(io::Error::other("not a regular file"));
    }
    let stamp = crate::resource::FileStamp::from_metadata(&metadata);
    if cached == Some(&stamp) {
        return Ok(FilePrefix { stamp, bytes: None });
    }
    let mut bytes = Vec::with_capacity(max_bytes.min(4096));
    let mut chunk = [0; 4096];
    let mut lines = 0;
    while bytes.len() < max_bytes && lines < max_lines {
        permit.check().map_err(io::Error::other)?;
        let limit = chunk.len().min(max_bytes - bytes.len());
        let count = file.read(&mut chunk[..limit])?;
        if count == 0 {
            break;
        }
        let mut end = count;
        for (index, byte) in chunk[..count].iter().enumerate() {
            if *byte == b'\n' {
                lines += 1;
                if lines == max_lines {
                    end = index + 1;
                    break;
                }
            }
        }
        bytes.extend_from_slice(&chunk[..end]);
    }
    permit.check().map_err(io::Error::other)?;
    Ok(FilePrefix {
        stamp,
        bytes: Some(bytes),
    })
}

fn read_text_file_snapshot_after(
    path: &Path,
    permit: &WorkerPermit,
    after_read: impl FnOnce(),
) -> io::Result<Arc<ResourceData>> {
    read_file_snapshot_after(
        path,
        permit,
        Identity::Prove,
        |file, permit| {
            crate::input_safety::read_text_checked(file, || {
                permit.check().map_err(io::Error::other)
            })
        },
        after_read,
    )
}

/// Whether a snapshot proves its canonical logical identity. Buffer loads
/// prove it; bounded scans (previews, indexes, sidecars) skip the resolution
/// unless a mounted origin needs the canonical namespace anyway.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Identity {
    Prove,
    Skip,
}

fn read_file_snapshot_after(
    path: &Path,
    permit: &WorkerPermit,
    identity: Identity,
    read: impl FnOnce(&mut fs::File, &WorkerPermit) -> io::Result<Vec<u8>>,
    after_read: impl FnOnce(),
) -> io::Result<Arc<ResourceData>> {
    read_file_snapshot_with_origin(path, permit, identity, read, after_read, |file, permit| {
        read_origin(file, Some(permit))
    })
}

/// The canonical path must name the descriptor's generation too, so an
/// identity is never paired with bytes from another file. A resolution
/// failure after a successful open means the path changed under the read.
fn read_file_snapshot_with_origin(
    path: &Path,
    permit: &WorkerPermit,
    identity: Identity,
    read: impl FnOnce(&mut fs::File, &WorkerPermit) -> io::Result<Vec<u8>>,
    after_read: impl FnOnce(),
    origin: impl FnOnce(
        &fs::File,
        &WorkerPermit,
    ) -> io::Result<Option<Arc<crate::resource::OriginDescriptor>>>,
) -> io::Result<Arc<ResourceData>> {
    let proof = validate_file(path, permit, identity, read, after_read, origin)?;
    let backing = match (&proof.origin, &proof.identity) {
        (Some(_), Some(identity)) => identity.path().to_owned(),
        _ => path.to_owned(),
    };
    let mut resource = ResourceData::from_file_snapshot(proof.value, &backing, proof.stamp);
    let private = Arc::get_mut(&mut resource).expect("private snapshot");
    private.origin = proof.origin;
    private.identity = proof.identity;
    Ok(resource)
}

struct FileProof<T> {
    value: T,
    origin: Option<Arc<crate::resource::OriginDescriptor>>,
    identity: Option<crate::resource::LocalIdentity>,
    stamp: crate::resource::FileStamp,
}

/// Prove an alias against the same descriptor and path checks as a load,
/// without rereading the retained snapshot's bytes.
pub(crate) fn retained_alias_matches(
    path: &Path,
    identity: &crate::resource::LocalIdentity,
    stamp: &crate::resource::FileStamp,
    permit: &WorkerPermit,
) -> bool {
    validate_file(
        path,
        permit,
        Identity::Prove,
        |_, _| Ok(()),
        || {},
        |_, _| Ok(None),
    )
    .is_ok_and(|proof| proof.identity.as_ref() == Some(identity) && &proof.stamp == stamp)
}

fn validate_file<T>(
    path: &Path,
    permit: &WorkerPermit,
    identity: Identity,
    read: impl FnOnce(&mut fs::File, &WorkerPermit) -> io::Result<T>,
    after_read: impl FnOnce(),
    origin: impl FnOnce(
        &fs::File,
        &WorkerPermit,
    ) -> io::Result<Option<Arc<crate::resource::OriginDescriptor>>>,
) -> io::Result<FileProof<T>> {
    permit.check().map_err(io::Error::other)?;
    let mut file = open_candidate(path)?;
    let before = file.metadata()?;
    if !before.is_file() {
        let message = if before.is_dir() {
            format!("target is a directory: {}", path.display())
        } else {
            "not a regular file".to_owned()
        };
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            SnapshotError::NotRegular(message),
        ));
    }
    let value = read(&mut file, permit)?;
    after_read();
    let origin = origin(&file, permit)?;
    let changed = || io::Error::other(SnapshotError::Changed);
    let canonical = if origin.is_some() || identity == Identity::Prove {
        permit.check().map_err(io::Error::other)?;
        match fs::canonicalize(path) {
            Ok(canonical) => {
                let resolved = fs::metadata(&canonical).map_err(|_| changed())?;
                Some((canonical, resolved))
            }
            // A platform without path resolution (some WASI builds) proves no
            // identity; the snapshot keeps raw-key identity as before.
            Err(error) if error.kind() == io::ErrorKind::Unsupported && origin.is_none() => None,
            Err(_) => return Err(changed()),
        }
    } else {
        None
    };
    let after = file.metadata()?;
    let current = fs::metadata(path)?;
    permit.check().map_err(io::Error::other)?;
    let stamp = crate::resource::FileStamp::from_metadata(&after);
    if stamp != crate::resource::FileStamp::from_metadata(&before)
        || stamp != crate::resource::FileStamp::from_metadata(&current)
        || canonical.as_ref().is_some_and(|(_, resolved)| {
            stamp != crate::resource::FileStamp::from_metadata(resolved)
        })
    {
        return Err(changed());
    }
    let identity = canonical.map(|(canonical, _)| crate::resource::LocalIdentity::new(canonical));
    Ok(FileProof {
        value,
        origin,
        identity,
        stamp,
    })
}

#[cfg(unix)]
fn open_candidate(path: &Path) -> io::Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
}

#[cfg(not(unix))]
fn open_candidate(path: &Path) -> io::Result<fs::File> {
    fs::File::open(path)
}

fn read_raw_checked(file: &mut fs::File, permit: &WorkerPermit) -> io::Result<Vec<u8>> {
    read_raw_checked_bounded(file, permit, None)
}

/// Read bytes from an already validated descriptor without imposing pathname authority.
pub(crate) fn read_raw_checked_bounded(
    file: &mut fs::File,
    permit: &WorkerPermit,
    maximum: Option<usize>,
) -> io::Result<Vec<u8>> {
    use io::Read;
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 64 * 1024];
    loop {
        permit.check().map_err(io::Error::other)?;
        let read_limit = maximum.map_or(chunk.len(), |maximum| {
            maximum
                .saturating_sub(bytes.len())
                .saturating_add(1)
                .min(chunk.len())
        });
        let count = file.read(&mut chunk[..read_limit])?;
        if count == 0 {
            return Ok(bytes);
        }
        if maximum.is_some_and(|maximum| count > maximum.saturating_sub(bytes.len())) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                SnapshotError::TooLarge,
            ));
        }
        if let Some(maximum) = maximum
            && bytes.capacity() - bytes.len() < count
        {
            let needed = bytes.len() + count;
            let capacity = needed.max(bytes.capacity().saturating_mul(2)).min(maximum);
            bytes.reserve_exact(capacity - bytes.len());
        }
        bytes.extend_from_slice(&chunk[..count]);
    }
}

pub(crate) struct Envelope {
    pub resource: Arc<ResourceData>,
    pub mode: &'static MajorMode,
    pub path: PathBuf,
    pub styled: Option<Vec<String>>,
}
pub(crate) fn load(
    catalog: &pere_core::mode::Catalog,
    path: &Path,
    pin: Option<&str>,
    preferred: Option<&'static MajorMode>,
    width: usize,
    permit: Option<&WorkerPermit>,
    raw: impl FnOnce(&Path, Option<&str>, &'static MajorMode, usize) -> io::Result<LoadedText>,
) -> io::Result<Envelope> {
    load_after_snapshot(catalog, path, pin, preferred, width, permit, || {}, raw)
}

#[allow(clippy::too_many_arguments)] // Snapshot receiver plus the existing read transaction and test hook.
pub(crate) fn load_after_snapshot(
    catalog: &pere_core::mode::Catalog,
    path: &Path,
    pin: Option<&str>,
    preferred: Option<&'static MajorMode>,
    width: usize,
    permit: Option<&WorkerPermit>,
    after_read: impl FnOnce(),
    raw: impl FnOnce(&Path, Option<&str>, &'static MajorMode, usize) -> io::Result<LoadedText>,
) -> io::Result<Envelope> {
    let mode = preferred.unwrap_or_else(|| catalog.mode_for(path));
    let disk_snapshot =
        !is_virtual(path) && pin.is_none() && !mode.is_session_buffer() && !is_stdin_buffer(path);
    let (mut resource, styled) = if is_virtual(path) {
        let permit =
            permit.ok_or_else(|| io::Error::other("resource loading requires a worker"))?;
        (
            frontend::read(permit, path, pin, false).expect("registered resource")?,
            None,
        )
    } else if disk_snapshot {
        let permit =
            permit.ok_or_else(|| io::Error::other("resource loading requires a worker"))?;
        let resource =
            read_text_file_snapshot_after(path, permit, after_read).map_err(|error| {
                let message = error.to_string();
                let message = if message.starts_with("target is a directory: ") {
                    message
                } else {
                    format!("{}: {message}", path.display())
                };
                io::Error::new(error.kind(), message)
            })?;
        (resource, None)
    } else {
        let _ = after_read;
        let loaded = raw(path, pin, mode, width)?;
        (
            ResourceData::from_file(loaded.plain, pin.map(str::to_owned), path),
            loaded.styled,
        )
    };
    if resource.authority.is_none() && !disk_snapshot && !is_stdin_buffer(path) {
        attach_origin(&mut resource, path, permit)?;
    }
    let presented = if resource.origin.is_some() && resource.authority.is_none() {
        let canonical = if disk_snapshot {
            resource
                .identity
                .as_ref()
                .expect("disk snapshot proves its identity")
                .path()
                .to_owned()
        } else {
            fs::canonicalize(path)?
        };
        Arc::get_mut(&mut resource)
            .ok_or_else(|| {
                io::Error::other("mounted namespace admission requires a private snapshot")
            })?
            .backing_path = Some(canonical.clone());
        canonical
    } else {
        path.to_owned()
    };
    let path = resource
        .authority
        .as_ref()
        .map_or_else(|| presented, |authority| authority.path().to_owned());
    let mode = preferred.map_or_else(|| mode_for_resource_in(catalog, &path, &resource), Ok)?;
    Ok(Envelope {
        resource,
        mode,
        path,
        styled,
    })
}

/// Non-disk envelopes keep their existing optional mounted-origin policy.
/// Ordinary disk snapshots read the origin inside the descriptor transaction.
pub(crate) fn attach_origin(
    resource: &mut Arc<ResourceData>,
    path: &Path,
    permit: Option<&WorkerPermit>,
) -> io::Result<()> {
    #[cfg(not(target_os = "linux"))]
    let _ = (resource, path, permit);
    #[cfg(target_os = "linux")]
    if permit.is_some() {
        let file = match open_candidate(path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
        };
        Arc::get_mut(resource)
            .ok_or_else(|| io::Error::other("origin admission requires a private snapshot"))?
            .origin = read_origin(&file, permit)?;
    }
    Ok(())
}

fn read_origin(
    file: &fs::File,
    permit: Option<&WorkerPermit>,
) -> io::Result<Option<Arc<crate::resource::OriginDescriptor>>> {
    #[cfg(not(target_os = "linux"))]
    let _ = (file, permit);
    #[cfg(target_os = "linux")]
    if let Some(permit) = permit {
        permit.check().map_err(io::Error::other)?;
        let mut bytes = [0u8; 32768];
        let count = match rustix::fs::fgetxattr(file, c"user.pere.origin", &mut bytes[..]) {
            Ok(count) => count,
            Err(
                rustix::io::Errno::NODATA | rustix::io::Errno::OPNOTSUPP | rustix::io::Errno::NOENT,
            ) => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        permit.check().map_err(io::Error::other)?;
        let value = serde_json::from_slice(&bytes[..count]).map_err(io::Error::other)?;
        return crate::resource::OriginDescriptor::decode(&value)
            .map(|origin| Some(Arc::new(origin)));
    }
    Ok(None)
}

#[cfg(target_os = "linux")]
#[cfg(test)]
pub(crate) use tests::{bounded_after, wait_for_rejection};
#[cfg(target_os = "linux")]
#[cfg(test)]
mod tests;
