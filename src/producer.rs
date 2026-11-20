//! Explicit immutable context for a producer's displayed packet.
//! This identifies one containing document; it does not map packet positions.
use crate::position::Snapshot;
use crate::{resource::ResourceData, worker::WorkerPermit};
use std::{io::Read, path::Path, sync::Arc};

pub(crate) struct Context {
    pub(crate) document: Arc<Snapshot>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Sidecar {
    version: u32,
    document: std::path::PathBuf,
}

fn read(
    permit: &WorkerPermit,
    path: &Path,
    limit: usize,
) -> Result<(Vec<u8>, crate::resource::FileStamp), String> {
    permit.check()?;
    let mut file =
        std::fs::File::open(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let before = file.metadata().map_err(|error| error.to_string())?;
    if !before.is_file() || before.len() > limit as u64 {
        return Err(format!(
            "{}: expected a regular file of at most {limit} bytes",
            path.display()
        ));
    }
    let mut bytes = Vec::with_capacity(before.len() as usize);
    let mut chunk = [0; 16384];
    loop {
        permit.check()?;
        let count = file.read(&mut chunk).map_err(|error| error.to_string())?;
        if count == 0 {
            break;
        }
        if bytes.len().saturating_add(count) > limit {
            return Err(format!("{}: input exceeds {limit} bytes", path.display()));
        }
        bytes.extend_from_slice(&chunk[..count]);
    }
    let after = file.metadata().map_err(|error| error.to_string())?;
    let current = std::fs::metadata(path).map_err(|error| error.to_string())?;
    if crate::resource::FileStamp::from_metadata(&before)
        != crate::resource::FileStamp::from_metadata(&after)
        || crate::resource::FileStamp::from_metadata(&after)
            != crate::resource::FileStamp::from_metadata(&current)
    {
        return Err(format!(
            "{}: source changed while loading context",
            path.display()
        ));
    }
    Ok((bytes, crate::resource::FileStamp::from_metadata(&after)))
}

pub(crate) fn load(permit: &WorkerPermit, path: &Path) -> Result<Arc<Context>, String> {
    let (bytes, _) = read(permit, path, 16384)?;
    let sidecar: Sidecar =
        serde_json::from_slice(&bytes).map_err(|error| format!("Source context: {error}"))?;
    if sidecar.version != 1 || !sidecar.document.is_absolute() {
        return Err("Source context requires version 1 and one absolute document path".into());
    }
    let path = sidecar
        .document
        .canonicalize()
        .map_err(|error| format!("Source context: {error}"))?;
    let (bytes, stamp) = read(permit, &path, 4 * 1024 * 1024)?;
    std::str::from_utf8(&bytes).map_err(|error| format!("Source context: {error}"))?;
    // The coherent reader checked this generation across the bytes it read.
    let resource = ResourceData::from_file_snapshot(bytes, &path, stamp);
    Ok(Arc::new(Context {
        document: Arc::new(Snapshot { path, resource }),
    }))
}
