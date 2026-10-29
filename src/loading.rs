//! Immutable resource loading envelope shared by interactive and headless
//! consumers. Mode selection consumes supplied metadata only at this boundary.
use crate::{
    mode::{self, LoadedText, MajorMode},
    resource::ResourceData,
    worker::WorkerPermit,
};
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
};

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
    read_file_snapshot_after(path, permit, read_raw_checked, || {})
}

/// Capture one coherent regular-file generation without retaining more than
/// `max_bytes`. The limit is checked during reading, including growing files.
pub(crate) fn read_file_snapshot_bounded(
    path: &Path,
    permit: &WorkerPermit,
    max_bytes: usize,
) -> io::Result<Arc<ResourceData>> {
    read_file_snapshot_bounded_after(path, permit, max_bytes, || {})
}

pub(crate) fn read_file_snapshot_bounded_after(
    path: &Path,
    permit: &WorkerPermit,
    max_bytes: usize,
    after_read: impl FnOnce(),
) -> io::Result<Arc<ResourceData>> {
    read_file_snapshot_after(
        path,
        permit,
        |file, permit| read_raw_checked_bounded(file, permit, Some(max_bytes)),
        after_read,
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
        |file, permit| {
            crate::input_safety::read_text_checked(file, || {
                permit.check().map_err(io::Error::other)
            })
        },
        after_read,
    )
}

fn read_file_snapshot_after(
    path: &Path,
    permit: &WorkerPermit,
    read: impl FnOnce(&mut fs::File, &WorkerPermit) -> io::Result<Vec<u8>>,
    after_read: impl FnOnce(),
) -> io::Result<Arc<ResourceData>> {
    read_file_snapshot_with_origin(path, permit, read, after_read, |file, permit| {
        read_origin(file, Some(permit))
    })
}

fn read_file_snapshot_with_origin(
    path: &Path,
    permit: &WorkerPermit,
    read: impl FnOnce(&mut fs::File, &WorkerPermit) -> io::Result<Vec<u8>>,
    after_read: impl FnOnce(),
    origin: impl FnOnce(
        &fs::File,
        &WorkerPermit,
    ) -> io::Result<Option<Arc<crate::resource::OriginDescriptor>>>,
) -> io::Result<Arc<ResourceData>> {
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
    let bytes = read(&mut file, permit)?;
    after_read();
    let origin = origin(&file, permit)?;
    let backing = if origin.is_some() {
        fs::canonicalize(path)?
    } else {
        path.to_owned()
    };
    let after = file.metadata()?;
    let current = fs::metadata(path)?;
    permit.check().map_err(io::Error::other)?;
    let stamp = crate::resource::FileStamp::from_metadata(&after);
    if stamp != crate::resource::FileStamp::from_metadata(&before)
        || stamp != crate::resource::FileStamp::from_metadata(&current)
    {
        return Err(io::Error::other(SnapshotError::Changed));
    }
    let mut resource = ResourceData::from_file_snapshot(bytes, &backing, stamp);
    Arc::get_mut(&mut resource)
        .expect("private snapshot")
        .origin = origin;
    Ok(resource)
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
        if let Some(maximum) = maximum {
            if bytes.capacity() - bytes.len() < count {
                let needed = bytes.len() + count;
                let capacity = needed.max(bytes.capacity().saturating_mul(2)).min(maximum);
                bytes.reserve_exact(capacity - bytes.len());
            }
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
    path: &Path,
    pin: Option<&str>,
    preferred: Option<&'static MajorMode>,
    width: usize,
    permit: Option<&WorkerPermit>,
    raw: impl FnOnce(&Path, Option<&str>, &'static MajorMode, usize) -> io::Result<LoadedText>,
) -> io::Result<Envelope> {
    load_after_snapshot(path, pin, preferred, width, permit, || {}, raw)
}

pub(crate) fn load_after_snapshot(
    path: &Path,
    pin: Option<&str>,
    preferred: Option<&'static MajorMode>,
    width: usize,
    permit: Option<&WorkerPermit>,
    after_read: impl FnOnce(),
    raw: impl FnOnce(&Path, Option<&str>, &'static MajorMode, usize) -> io::Result<LoadedText>,
) -> io::Result<Envelope> {
    let mode = preferred.unwrap_or_else(|| mode::mode_for(path));
    let disk_snapshot = !crate::frontend::is_virtual(path)
        && pin.is_none()
        && !mode.is_special()
        && !crate::paths::is_stdin_buffer(path);
    let (mut resource, styled) = if crate::frontend::is_virtual(path) {
        let permit =
            permit.ok_or_else(|| io::Error::other("resource loading requires a worker"))?;
        (
            crate::frontend::read(permit, path, pin, false).expect("registered resource")?,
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
    if resource.authority.is_none() && !disk_snapshot && !crate::paths::is_stdin_buffer(path) {
        attach_origin(&mut resource, path, permit)?;
    }
    let presented = if resource.origin.is_some() && resource.authority.is_none() {
        let canonical = if disk_snapshot {
            resource
                .backing_path
                .clone()
                .expect("disk snapshot backing")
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
    let mode = preferred.map_or_else(|| mode::mode_for_resource(&path, &resource), Ok)?;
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
        use std::os::fd::AsRawFd;
        permit.check().map_err(io::Error::other)?;
        let mut bytes = [0u8; 32768];
        // SAFETY: the descriptor and writable fixed-size buffer outlive this call.
        let count = unsafe {
            libc::fgetxattr(
                file.as_raw_fd(),
                c"user.ov.origin".as_ptr(),
                bytes.as_mut_ptr().cast(),
                bytes.len(),
            )
        };
        if count < 0 {
            let error = io::Error::last_os_error();
            if matches!(
                error.raw_os_error(),
                Some(libc::ENODATA | libc::EOPNOTSUPP | libc::ENOENT)
            ) {
                return Ok(None);
            }
            return Err(error);
        }
        permit.check().map_err(io::Error::other)?;
        let value = serde_json::from_slice(&bytes[..count as usize]).map_err(io::Error::other)?;
        return crate::resource::OriginDescriptor::decode(&value)
            .map(|origin| Some(Arc::new(origin)));
    }
    Ok(None)
}

#[cfg(target_os = "linux")]
#[cfg(test)]
mod tests;
