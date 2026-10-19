//! Registered duplex resource providers. Transport and mode/window owners are
//! separate; immutable resource reads enter the ordinary preparation pipeline.
mod protocol;
mod transport;
use crate::{resource::ResourceData, worker::WorkerPermit};
pub(crate) use protocol::{directory, is_virtual, root, uri, virtual_path};
pub(crate) use protocol::{Control, Target};
use std::{
    io,
    path::Path,
    sync::{Arc, OnceLock, Weak},
};
pub(crate) use transport::{Client, Connection};
static ACTIVE: OnceLock<Weak<Client>> = OnceLock::new();
pub(crate) fn connect(fd: i32) -> io::Result<Connection> {
    let connection = Connection::from_fd(fd)?;
    ACTIVE
        .set(Arc::downgrade(&connection.client))
        .map_err(|_| io::Error::other("frontend already connected"))?;
    Ok(connection)
}

/// Register resource authority for a one-shot print without inventing UI handles.
pub(crate) fn connect_for_print(fd: i32) -> io::Result<Connection> {
    let connection = connect(fd)?;
    connection.client.initialize_for_print()?;
    Ok(connection)
}
pub(crate) fn active() -> Option<Arc<Client>> {
    ACTIVE.get()?.upgrade()
}
/// The provider context for a link, including generated resources without file origins.
pub(crate) fn link_resolution_uri(
    client: Option<&Client>,
    target: &str,
    source: Option<&ResourceData>,
    fallback: &Path,
) -> Option<String> {
    if client.is_some_and(|client| client.accepts(target)) {
        return Some(target.to_owned());
    }
    // An absolute file link names a host file; the provider would echo it
    // back, so resolving it locally saves a controller round trip.
    if crate::file_link::is_absolute_file_link(target) {
        return None;
    }
    match source {
        Some(source) => source
            .authority
            .as_ref()
            .and_then(|authority| uri(authority.path())),
        None => uri(fallback),
    }
}

#[cfg(test)]
pub(crate) fn test_connection(
    initial: Option<serde_json::Value>,
) -> (Connection, std::os::unix::net::UnixStream) {
    transport::test_connection(initial)
}
pub(crate) fn label(path: &Path) -> Option<String> {
    is_virtual(path).then(|| uri(path)).flatten()
}
pub(crate) fn read(
    permit: &WorkerPermit,
    path: &Path,
    pin: Option<&str>,
    fresh: bool,
) -> Option<io::Result<Arc<ResourceData>>> {
    is_virtual(path).then(|| {
        let client = active().ok_or_else(|| io::Error::other("controller disconnected"))?;
        let uri = uri(path).ok_or_else(|| io::Error::other("invalid registered resource path"))?;
        client.read_fresh(permit, &uri, pin, fresh)
    })
}

/// A lifetime discriminator shared by transport and its controller adapter.
pub(crate) fn discriminator(prefix: &str) -> String {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let clock = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    format!(
        "{prefix}{}-{clock:x}-{}",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn absolute_file_links_resolve_without_the_provider() {
        let host = super::virtual_path("vfs://cards/list").unwrap();
        let resolve = |target| super::link_resolution_uri(None, target, None, &host);
        assert_eq!(resolve("file:~/src/notes/C463/index.org"), None);
        assert_eq!(resolve("file:/src/notes/C463/index.org::*Task"), None);
        assert_eq!(resolve("file-rev:623257e1:/src/README.md"), None);
        assert_eq!(
            resolve("file:C463/index.org").as_deref(),
            Some("vfs://cards/list")
        );
        assert_eq!(resolve("id:org:01a1").as_deref(), Some("vfs://cards/list"));
    }
}
