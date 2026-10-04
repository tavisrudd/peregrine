//! Immutable resource loading envelope shared by interactive and headless
//! consumers. Mode selection consumes supplied metadata only at this boundary.
use crate::{
    mode::{self, LoadedText, MajorMode},
    resource::ResourceData,
    worker::WorkerPermit,
};
use std::{
    io,
    path::{Path, PathBuf},
    sync::Arc,
};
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
    let (mut resource, styled) = if crate::frontend::is_virtual(path) {
        let permit =
            permit.ok_or_else(|| io::Error::other("resource loading requires a worker"))?;
        (
            crate::frontend::read(permit, path, pin, false).expect("registered resource")?,
            None,
        )
    } else {
        let mode = preferred.unwrap_or_else(|| mode::mode_for(path));
        let loaded = raw(path, pin, mode, width)?;
        (
            ResourceData::from_file(loaded.plain, pin.map(str::to_owned), path),
            loaded.styled,
        )
    };
    if resource.authority.is_none() && !crate::paths::is_stdin_buffer(path) {
        attach_origin(&mut resource, path, permit)?;
    }
    let presented = if resource.origin.is_some() && resource.authority.is_none() {
        let canonical = std::fs::canonicalize(path)?;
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

/// Mounted resources carry the same optional origin descriptor as socket reads.
/// This runs only on a worker and never turns the origin into physical backing.
pub(crate) fn attach_origin(
    resource: &mut Arc<ResourceData>,
    path: &Path,
    permit: Option<&WorkerPermit>,
) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    if let Some(permit) = permit {
        use std::os::unix::ffi::OsStrExt;
        permit.check().map_err(io::Error::other)?;
        let path = std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(io::Error::other)?;
        let mut bytes = [0u8; 32768];
        // SAFETY: both C strings and the writable fixed-size buffer live through this call.
        let count = unsafe {
            libc::getxattr(
                path.as_ptr(),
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
                return Ok(());
            }
            return Err(error);
        }
        permit.check().map_err(io::Error::other)?;
        let value = serde_json::from_slice(&bytes[..count as usize]).map_err(io::Error::other)?;
        let origin = crate::resource::OriginDescriptor::decode(&value)?;
        Arc::get_mut(resource)
            .ok_or_else(|| io::Error::other("origin admission requires a private snapshot"))?
            .origin = Some(Arc::new(origin));
    }
    Ok(())
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::os::unix::{ffi::OsStrExt, fs::symlink};
    #[test]
    fn mounted_alias_load_keeps_physical_origin_and_canonical_link_namespace() {
        let fixture = crate::test_fixtures::FixtureDir::new(&[(
            "mount/notes/C1/index.org",
            b"* Member\nBody\n",
        )]);
        let root = fixture.path().to_owned();
        let canonical = root.join("mount/notes/C1/index.org");
        std::fs::create_dir_all(canonical.parent().unwrap()).unwrap();
        std::fs::write(&canonical, "* Member\nBody\n").unwrap();
        symlink("notes/C1", root.join("mount/C1")).unwrap();
        let physical = root.join("external-notes/C1/index.org");
        let metadata = serde_json::to_vec(&serde_json::json!({"path":physical,"cwd":physical.parent(),"repository":root.join("external-notes"),"link_repository":root.join("project")})).unwrap();
        let cpath = std::ffi::CString::new(canonical.as_os_str().as_bytes()).unwrap();
        // SAFETY: valid C strings and metadata bytes remain alive for the call.
        assert_eq!(
            unsafe {
                libc::setxattr(
                    cpath.as_ptr(),
                    c"user.ov.origin".as_ptr(),
                    metadata.as_ptr().cast(),
                    metadata.len(),
                    0,
                )
            },
            0
        );
        let alias = root.join("mount/C1/index.org");
        let loaded = crate::worker::WorkerJob::spawn("Mounted load fixture", move |permit| {
            load(&alias, None, None, 100, Some(permit), |path, _, _, _| {
                Ok(LoadedText {
                    plain: std::fs::read(path)?,
                    styled: None,
                })
            })
            .map_err(|error| error.to_string())
        })
        .wait_result()
        .unwrap();
        assert_eq!(loaded.path, canonical);
        assert_eq!(loaded.resource.backing_path.as_ref(), Some(&canonical));
        let origin = loaded.resource.origin.as_ref().unwrap();
        assert_eq!(origin.path, physical);
        assert_eq!(origin.link_repository.as_ref(), Some(&root.join("project")));
        let origins = crate::document::origins::Origins::identity(
            loaded.resource.text().unwrap(),
            &loaded.path,
            loaded.resource.clone(),
        );
        assert_eq!(origins.resolve(0).unwrap().source.path, physical);
    }
}
