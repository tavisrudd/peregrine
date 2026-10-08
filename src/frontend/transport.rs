//! Bounded nonblocking socket service and worker-only resource requests.
use super::protocol::{self, Configuration, Request};
use crate::resource::ResourceData;
use crate::worker::{WorkerJob, WorkerPermit};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex, Weak};
use std::time::{Duration, Instant};

const MAX_RECORD: usize = 32 * 1024 * 1024;
const MAX_PENDING: usize = 32;
const MAX_CONTROL: usize = 16;
const MAX_LIST_ENTRIES: usize = 4096;
const MAX_RESOURCES: usize = 128;
const MAX_QUEUED_BYTES: usize = 8 * 1024 * 1024;
const MAX_CACHED_BYTES: usize = 16 * 1024 * 1024;
type Reply = Result<Value, String>;
type Key = (String, Option<String>);
/// An RPC/initialization operation is bounded even inside a persistent service.
struct Operation<'a> {
    permit: &'a WorkerPermit,
    deadline: Instant,
}
impl<'a> Operation<'a> {
    fn new(permit: &'a WorkerPermit) -> Self {
        let deadline = Instant::now() + Duration::from_secs(10);
        Self {
            permit,
            deadline: permit.deadline().map_or(deadline, |due| deadline.min(due)),
        }
    }
    fn check(&self) -> io::Result<()> {
        self.permit.check().map_err(io::Error::other)?;
        if Instant::now() >= self.deadline {
            Err(io::Error::other("frontend operation timed out"))
        } else {
            Ok(())
        }
    }
}

#[derive(Default)]
struct Slot {
    generation: u64,
    snapshot: Option<Arc<ResourceData>>,
    observed: Arc<AtomicU64>,
    canonical: Option<String>,
}

struct Authority {
    client: Weak<Client>,
    uri: String,
    path: std::path::PathBuf,
    pin: Option<String>,
    observed: Arc<AtomicU64>,
    at: u64,
}
impl crate::resource::SnapshotAuthority for Authority {
    fn path(&self) -> &std::path::Path {
        &self.path
    }
    fn matches(&self, path: &std::path::Path, pin: Option<&str>) -> bool {
        self.path == path && self.pin.as_deref() == pin
    }
    fn current(&self) -> Option<bool> {
        let client = self.client.upgrade()?;
        client
            .connected
            .load(Ordering::Acquire)
            .then(|| self.observed.load(Ordering::Acquire) == self.at)
    }
    fn change(&self) -> Option<u64> {
        let client = self.client.upgrade()?;
        client
            .connected
            .load(Ordering::Acquire)
            .then(|| self.observed.load(Ordering::Acquire))
    }
    fn read(&self, permit: &WorkerPermit, fresh: bool) -> io::Result<Arc<ResourceData>> {
        let client = self
            .client
            .upgrade()
            .ok_or_else(|| io::Error::other("controller disconnected"))?;
        client.read_fresh(permit, &self.uri, self.pin.as_deref(), fresh)
    }
}
pub(crate) struct Client {
    pub(crate) epoch: String,
    outgoing: mpsc::SyncSender<Vec<u8>>,
    queued: AtomicUsize,
    controls: mpsc::SyncSender<Request>,
    ready: Mutex<mpsc::Receiver<Request>>,
    controls_waiting: AtomicUsize,
    configuration: Mutex<Option<Configuration>>,
    registration: std::sync::OnceLock<Configuration>,
    admitted: Mutex<HashSet<String>>,
    pending: Mutex<HashMap<String, mpsc::SyncSender<Reply>>>,
    resources: Mutex<HashMap<Key, Slot>>,
    next: AtomicU64,
    connected: AtomicBool,
}

pub(crate) struct Connection {
    pub(crate) client: Arc<Client>,
    socket: UnixStream,
    _pump: WorkerJob<()>,
}
impl Drop for Connection {
    fn drop(&mut self) {
        self.client.disconnect("frontend closed");
        let _ = self.socket.shutdown(std::net::Shutdown::Both);
    }
}

impl Connection {
    /// Own only a CLOEXEC duplicate; the inherited descriptor is transferred.
    pub(crate) fn from_fd(fd: i32) -> io::Result<Self> {
        if fd < 3 {
            return Err(io::Error::other("frontend FD must be at least 3"));
        }
        // SAFETY: duplicate a supplied live FD, then own only the duplicate.
        let socket = unsafe {
            let owned = libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 3);
            if owned < 0 {
                return Err(io::Error::last_os_error());
            }
            libc::close(fd);
            UnixStream::from_raw_fd(owned)
        };
        Self::from_socket(socket)
    }
    pub(crate) fn from_socket(socket: UnixStream) -> io::Result<Self> {
        socket.set_nonblocking(true)?;
        let guard = socket.try_clone()?;
        let (send, outgoing) = mpsc::sync_channel(MAX_PENDING);
        let (controls, ready) = mpsc::sync_channel(MAX_CONTROL);
        let client = Arc::new(Client {
            epoch: super::discriminator("e"),
            outgoing: send,
            queued: AtomicUsize::new(0),
            controls,
            ready: Mutex::new(ready),
            controls_waiting: AtomicUsize::new(0),
            configuration: Mutex::new(None),
            registration: std::sync::OnceLock::new(),
            admitted: Mutex::new(HashSet::new()),
            pending: Mutex::new(HashMap::new()),
            resources: Mutex::new(HashMap::new()),
            next: AtomicU64::new(1),
            connected: AtomicBool::new(true),
        });
        let service = client.clone();
        let pump = WorkerJob::spawn_service("Frontend socket", move |permit| {
            let result = pump(socket, outgoing, &service, permit);
            service.disconnect(
                result
                    .as_ref()
                    .err()
                    .map_or("controller disconnected", String::as_str),
            );
            result
        });
        Ok(Self {
            client,
            socket: guard,
            _pump: pump,
        })
    }
}

impl Client {
    fn limit(&self) -> usize {
        self.configuration
            .lock()
            .unwrap()
            .as_ref()
            .map_or(MAX_RECORD, |config| config.record_bytes)
    }
    fn send(&self, value: Value) -> Result<(), String> {
        if !self.connected.load(Ordering::Acquire) {
            return Err("controller disconnected".into());
        }
        let mut record = serde_json::to_vec(&value).map_err(|error| error.to_string())?;
        record.push(b'\n');
        if record.len() > self.limit() {
            return Err("outgoing record too large".into());
        }
        let bytes = record.len();
        self.queued
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
                current
                    .checked_add(bytes)
                    .filter(|total| *total <= MAX_QUEUED_BYTES)
            })
            .map_err(|_| "outgoing byte queue full")?;
        if let Err(error) = self.outgoing.try_send(record) {
            self.queued.fetch_sub(bytes, Ordering::Relaxed);
            return Err(error.to_string());
        }
        Ok(())
    }
    fn error(&self, id: &Value, code: i32, message: &str) -> Result<(), String> {
        self.send(json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}}))
    }
    fn disconnect(&self, reason: &str) {
        self.connected.store(false, Ordering::Release);
        for (_, sender) in self.pending.lock().unwrap().drain() {
            let _ = sender.try_send(Err(reason.to_owned()));
        }
        crate::wake::request();
    }
    pub(crate) fn accepts(&self, uri: &str) -> bool {
        let Some((scheme, _)) = uri.split_once(':') else {
            return false;
        };
        self.registration.get().is_some_and(|configuration| {
            configuration.providers.iter().any(|provider| {
                provider
                    .schemes
                    .iter()
                    .any(|registered| registered == scheme)
                    && provider
                        .scopes
                        .iter()
                        .any(|scope| protocol::in_scope(uri, scope))
            })
        })
    }
    pub(crate) fn drained(&self) -> bool {
        self.queued.load(Ordering::Acquire) == 0
    }
    pub(crate) fn connected(&self) -> bool {
        self.connected.load(Ordering::Acquire)
    }
    pub(crate) fn needs_poll(&self) -> bool {
        self.controls_waiting.load(Ordering::Acquire) != 0
    }
    pub(crate) fn take(&self) -> Option<Request> {
        if !self.needs_poll() {
            return None;
        }
        let request = self.ready.try_lock().ok()?.try_recv().ok()?;
        self.controls_waiting.fetch_sub(1, Ordering::Release);
        Some(request)
    }

    pub(crate) fn initialize_for_print(&self) -> io::Result<()> {
        let request = self
            .ready
            .lock()
            .unwrap()
            .recv_timeout(std::time::Duration::from_secs(10))
            .map_err(|error| io::Error::other(format!("provider initialization: {error}")))?;
        self.controls_waiting.fetch_sub(1, Ordering::Release);
        let protocol::Control::Initialize(configuration) = request.control else {
            return Err(io::Error::other(
                "printing requires provider initialization",
            ));
        };
        self.initialize(
            configuration,
            &request.id,
            json!({
                "connection": self.epoch,
                "mode": "print",
            }),
        )
        .map_err(io::Error::other)
    }
    /// The UI adapter supplies actual registry/session identities. Transport
    /// never invents handles or advertises commands on the adapter's behalf.
    pub(crate) fn initialize(
        &self,
        configuration: Configuration,
        id: &str,
        result: Value,
    ) -> Result<(), String> {
        let mut current = self.configuration.lock().unwrap();
        if current.is_some() {
            return Err("frontend already initialized".into());
        }
        self.registration
            .set(configuration.clone())
            .map_err(|_| "frontend already initialized")?;
        *current = Some(configuration);
        drop(current);
        self.reply(id, Ok(result))
    }
    pub(crate) fn reply(&self, id: &str, result: Reply) -> Result<(), String> {
        if id.is_empty() {
            return Ok(());
        }
        self.admitted.lock().unwrap().remove(id);
        self.send(match result {
            Ok(result) => json!({"jsonrpc":"2.0","id":id,"result":result}),
            Err(message) => {
                json!({"jsonrpc":"2.0","id":id,"error":{"code":-32004,"message":message}})
            }
        })
    }
    fn message(&self, message: Value) -> Result<(), String> {
        if message["jsonrpc"] != "2.0" {
            return Err("expected JSON-RPC 2.0".into());
        }
        if let Some(method) = message["method"].as_str() {
            if method == "fs.changed" && message.get("id").is_none() {
                let uri = protocol::field(&message["params"], "uri", 8192)?;
                let configuration = self.configuration.lock().unwrap();
                if !configuration.as_ref().is_some_and(|config| {
                    config.providers.iter().any(|provider| {
                        provider
                            .scopes
                            .iter()
                            .any(|scope| protocol::in_scope(&uri, scope))
                    })
                }) {
                    return Err("notification outside initialized provider scope".into());
                }
                let revision = message["params"]
                    .get("revision")
                    .map(|_| protocol::field(&message["params"], "revision", 256))
                    .transpose()?;
                let mut resources = self.resources.lock().unwrap();
                for ((requested, pin), slot) in resources.iter_mut() {
                    if pin.is_some()
                        || (requested != &uri && slot.canonical.as_deref() != Some(uri.as_str()))
                    {
                        continue;
                    }
                    if revision.as_deref().is_some_and(|version| {
                        slot.snapshot
                            .as_ref()
                            .and_then(|snapshot| snapshot.version.as_deref())
                            == Some(version)
                    }) {
                        continue;
                    }
                    slot.generation = self.next.fetch_add(1, Ordering::Relaxed);
                    slot.observed.fetch_add(1, Ordering::Release);
                    slot.snapshot = None;
                }
                crate::wake::request();
                return Ok(());
            }
            if message.get("id").is_none() && method != "request.cancel" {
                return Ok(());
            }
            let id = message
                .get("id")
                .map(|_| protocol::field(&message, "id", 128))
                .transpose()?
                .unwrap_or_default();
            if !id.is_empty() && !id.starts_with("controller:") {
                return self.error(
                    &message["id"],
                    -32600,
                    "controller request ID needs controller: prefix",
                );
            }
            if method != "session.initialize" && self.configuration.lock().unwrap().is_none() {
                return if id.is_empty() {
                    Ok(())
                } else {
                    self.error(&message["id"], -32002, "frontend not initialized")
                };
            }
            let control = match protocol::decode_control(method, &message["params"]) {
                Ok(control) => control,
                Err(message) => {
                    return if id.is_empty() {
                        Ok(())
                    } else {
                        self.error(
                            &json!(id),
                            if message == "unknown method" {
                                -32601
                            } else {
                                -32602
                            },
                            &message,
                        )
                    };
                }
            };
            if !id.is_empty() {
                let mut admitted = self.admitted.lock().unwrap();
                if admitted.contains(&id) {
                    return Err("duplicate outstanding controller request ID".into());
                }
                if admitted.len() >= MAX_CONTROL {
                    drop(admitted);
                    return self.error(
                        &json!(id),
                        -32003,
                        "too many outstanding controller requests",
                    );
                }
                admitted.insert(id.clone());
            }
            self.controls_waiting.fetch_add(1, Ordering::Release);
            if self
                .controls
                .try_send(Request {
                    id: id.clone(),
                    control,
                })
                .is_err()
            {
                self.controls_waiting.fetch_sub(1, Ordering::Release);
                self.admitted.lock().unwrap().remove(&id);
                return if id.is_empty() {
                    Ok(())
                } else {
                    self.error(&json!(id), -32003, "controller command queue full")
                };
            }
            crate::wake::request();
            return Ok(());
        }
        let id = message["id"].as_str().ok_or("missing response ID")?;
        if !id.starts_with("ov:")
            || message.get("result").is_some() == message.get("error").is_some()
        {
            return Err("invalid response envelope".into());
        }
        if let Some(sender) = self.pending.lock().unwrap().remove(id) {
            let result = message.get("error").map_or_else(
                || Ok(message["result"].clone()),
                |error| Err(error.to_string()),
            );
            let _ = sender.try_send(result);
        }
        Ok(())
    }
    fn provider(&self, operation: &Operation<'_>, uri: &str, listing: bool) -> io::Result<String> {
        loop {
            operation.check()?;
            if !self.connected.load(Ordering::Acquire) {
                return Err(io::Error::other("controller disconnected"));
            }
            if let Some(config) = self.configuration.lock().unwrap().as_ref() {
                return config
                    .providers
                    .iter()
                    .find(|provider| {
                        provider
                            .scopes
                            .iter()
                            .any(|scope| protocol::in_scope(uri, scope))
                    })
                    .filter(|provider| !listing || provider.list)
                    .map(|provider| provider.id.clone())
                    .ok_or_else(|| {
                        io::Error::other("resource outside advertised provider capability")
                    });
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    fn request_operation(
        &self,
        operation: &Operation<'_>,
        method: &str,
        params: Value,
    ) -> io::Result<Value> {
        operation.check()?;
        let id = format!("ov:{}", self.next.fetch_add(1, Ordering::Relaxed));
        let (send, receive) = mpsc::sync_channel(1);
        {
            let mut pending = self.pending.lock().unwrap();
            let maximum = self
                .configuration
                .lock()
                .unwrap()
                .as_ref()
                .map_or(MAX_PENDING, |config| config.pending);
            if pending.len() >= maximum {
                return Err(io::Error::other("too many pending requests"));
            }
            pending.insert(id.clone(), send);
        }
        let result = (|| {
            self.send(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
                .map_err(io::Error::other)?;
            loop {
                operation.check()?;
                match receive.recv_timeout(Duration::from_millis(20)) {
                    Ok(result) => return result.map_err(io::Error::other),
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(error) => return Err(io::Error::other(error)),
                }
            }
        })();
        self.pending.lock().unwrap().remove(&id);
        if result.is_err() {
            let _ =
                self.send(json!({"jsonrpc":"2.0","method":"request.cancel","params":{"id":id}}));
        }
        result
    }
    pub(crate) fn resolve(
        &self,
        permit: &WorkerPermit,
        uri: &str,
        target: &str,
    ) -> io::Result<Value> {
        let operation = Operation::new(permit);
        let provider = self.provider(&operation, uri, false)?;
        self.request_operation(
            &operation,
            "fs.resolve",
            json!({"connection":self.epoch,"provider":provider,"uri":uri,"target":target}),
        )
    }
    pub(crate) fn list(
        &self,
        permit: &WorkerPermit,
        uri: &str,
    ) -> io::Result<Vec<std::path::PathBuf>> {
        let operation = Operation::new(permit);
        let provider = self.provider(&operation, uri, true)?;
        let result = self.request_operation(
            &operation,
            "fs.list",
            json!({"connection":self.epoch,"provider":provider,"uri":uri,"recursive":true}),
        )?;
        let entries = result["entries"]
            .as_array()
            .filter(|entries| entries.len() <= MAX_LIST_ENTRIES)
            .ok_or_else(|| io::Error::other("invalid directory entries"))?;
        let mut paths = Vec::with_capacity(entries.len());
        for entry in entries {
            operation.check()?;
            let child = protocol::field(entry, "uri", 8192).map_err(io::Error::other)?;
            if self.provider(&operation, &child, true)? != provider {
                return Err(io::Error::other("entry outside provider scope"));
            }
            let path = protocol::virtual_path(&child)?;
            // The provider owns logical directory membership; aliases and
            // status collections can legitimately name other scoped URIs.
            if !paths.contains(&path) {
                paths.push(path);
            }
        }
        Ok(paths)
    }
    #[cfg(test)]
    pub(crate) fn read(
        self: &Arc<Self>,
        permit: &WorkerPermit,
        uri: &str,
        pin: Option<&str>,
    ) -> io::Result<Arc<ResourceData>> {
        self.read_fresh(permit, uri, pin, false)
    }
    pub(crate) fn read_fresh(
        self: &Arc<Self>,
        permit: &WorkerPermit,
        uri: &str,
        pin: Option<&str>,
        fresh: bool,
    ) -> io::Result<Arc<ResourceData>> {
        self.read_with_context(&Operation::new(permit), uri, pin, fresh, true)
    }

    fn read_with_context(
        self: &Arc<Self>,
        operation: &Operation<'_>,
        uri: &str,
        pin: Option<&str>,
        fresh: bool,
        allow_context: bool,
    ) -> io::Result<Arc<ResourceData>> {
        operation.check()?;
        protocol::virtual_path(uri)?;
        let key = (uri.to_owned(), pin.map(str::to_owned));
        let generation = {
            let mut resources = self.resources.lock().unwrap();
            if !resources.contains_key(&key) && resources.len() >= MAX_RESOURCES {
                return Err(io::Error::other("too many virtual resources"));
            }
            if !fresh {
                let canonical = resources.get(&key).and_then(|slot| slot.canonical.as_ref());
                let retained = canonical
                    .and_then(|canonical| resources.get(&(canonical.clone(), key.1.clone())))
                    .or_else(|| resources.get(&key))
                    .and_then(|slot| slot.snapshot.as_ref());
                if let Some(snapshot) = retained {
                    if !allow_context && snapshot.producer.is_some() {
                        return Err(io::Error::other("nested producer context is unsupported"));
                    }
                    return Ok(snapshot.clone());
                }
            }
            let slot = resources.entry(key.clone()).or_default();
            slot.generation = self.next.fetch_add(1, Ordering::Relaxed);
            slot.generation
        };
        let provider = self.provider(operation, uri, false)?;
        let mut parameters = json!({"connection":self.epoch,"provider":provider,"uri":uri});
        if let Some(pin) = pin {
            parameters["revision"] = json!(pin);
        }
        let result = self.request_operation(operation, "fs.read", parameters)?;
        if result["uri"].as_str() != Some(uri) {
            return Err(io::Error::other("fs.read returned a different URI"));
        }
        let version = protocol::field(&result, "revision", 256).map_err(io::Error::other)?;
        let bytes = result["text"]
            .as_str()
            .ok_or_else(|| io::Error::other("fs.read needs text"))?
            .as_bytes()
            .to_vec();
        let canonical = result
            .get("canonical_uri")
            .map(|_| protocol::field(&result, "canonical_uri", 8192))
            .transpose()
            .map_err(io::Error::other)?
            .unwrap_or_else(|| uri.to_owned());
        let canonical_provider = self.provider(operation, &canonical, false)?;
        if canonical_provider != provider {
            return Err(io::Error::other("canonical URI changes provider"));
        }
        let canonical_path = protocol::virtual_path(&canonical)?;
        let origin = result
            .get("origin")
            .map(crate::resource::OriginDescriptor::decode)
            .transpose()?
            .map(Arc::new);
        let navigation = result
            .get("navigation")
            .map(crate::resource::NavigationContext::decode)
            .transpose()?
            .map(Arc::new);
        let producer = if let Some(context) = result.get("producer_context") {
            if !allow_context {
                return Err(io::Error::other("nested producer context is unsupported"));
            }
            let context_uri = protocol::field(context, "uri", 8192).map_err(io::Error::other)?;
            if context_uri == uri || context_uri == canonical {
                return Err(io::Error::other("self-referential producer context"));
            }
            // Context shares the provider snapshot contract and never acquires
            // generated packet positions or a disk-read authority.
            let resource = self.read_with_context(operation, &context_uri, None, fresh, false)?;
            let path = resource
                .origin
                .as_ref()
                .map(|origin| origin.path.clone())
                .unwrap_or(protocol::virtual_path(&context_uri)?);
            Some(Arc::new(crate::producer::Context {
                document: Arc::new(crate::document::origins::Snapshot { path, resource }),
            }))
        } else {
            None
        };
        let modified = if origin.is_some() {
            result
                .get("mtime_ns")
                .map(|value| {
                    let nanos = value
                        .as_u64()
                        .ok_or_else(|| io::Error::other("invalid mtime_ns"))?;
                    std::time::UNIX_EPOCH
                        .checked_add(Duration::from_nanos(nanos))
                        .ok_or_else(|| io::Error::other("mtime_ns exceeds clock range"))
                })
                .transpose()?
        } else {
            None
        };
        let mut snapshot = ResourceData::from_backend(bytes, key.1.clone(), version.into());
        operation.check()?;
        let mut resources = self.resources.lock().unwrap();
        operation.check()?;
        if !self.connected.load(Ordering::Acquire)
            || resources
                .get(&key)
                .is_none_or(|slot| slot.generation != generation)
        {
            return Err(io::Error::other("resource request superseded"));
        }
        let canonical_key = (canonical.clone(), key.1.clone());
        if resources
            .get(&canonical_key)
            .is_some_and(|slot| slot.generation > generation)
        {
            return Err(io::Error::other("canonical resource request superseded"));
        }
        if !resources.contains_key(&canonical_key) && resources.len() >= MAX_RESOURCES {
            return Err(io::Error::other("too many canonical resources"));
        }
        let observed = resources
            .entry(canonical_key.clone())
            .or_default()
            .observed
            .clone();
        let total: usize = resources
            .values()
            .filter_map(|slot| slot.snapshot.as_ref())
            .map(|resource| resource.bytes.len())
            .sum();
        if total + snapshot.bytes.len() > MAX_CACHED_BYTES {
            for slot in resources.values_mut() {
                slot.snapshot = None;
            }
        }
        let slot = resources.get_mut(&key).expect("registered request");
        slot.observed = observed.clone();
        let at = observed.load(Ordering::Acquire);
        let data = Arc::get_mut(&mut snapshot).expect("new snapshot is private");
        data.producer = producer;
        data.modified = modified;
        data.authority = Some(Arc::new(Authority {
            client: Arc::downgrade(self),
            uri: canonical.clone(),
            path: canonical_path,
            pin: key.1.clone(),
            observed: slot.observed.clone(),
            at,
        }));
        data.origin = origin;
        data.navigation = navigation;
        data.mime = result["mime"].as_str().map(Arc::from);
        data.name = result["name"]
            .as_str()
            .map(|name| Arc::from(crate::input_safety::sanitize_label(name).as_ref()));
        slot.canonical = Some(canonical.clone());
        slot.snapshot = Some(snapshot.clone());
        let canonical_slot = resources.get_mut(&canonical_key).expect("canonical slot");
        canonical_slot.generation = generation;
        canonical_slot.canonical = Some(canonical);
        canonical_slot.snapshot = Some(snapshot.clone());
        Ok(snapshot)
    }
}

fn pump(
    mut socket: UnixStream,
    outgoing: mpsc::Receiver<Vec<u8>>,
    client: &Client,
    permit: &WorkerPermit,
) -> Result<(), String> {
    let mut input = Vec::with_capacity(8192);
    let mut output = Vec::new();
    let mut sent = 0;
    let mut chunk = [0; 8192];
    while !permit.cancelled() {
        if sent == output.len() {
            output.clear();
            sent = 0;
            if let Ok(record) = outgoing.try_recv() {
                output = record;
            }
        }
        let mut descriptor = libc::pollfd {
            fd: socket.as_raw_fd(),
            events: libc::POLLIN
                | if sent < output.len() {
                    libc::POLLOUT
                } else {
                    0
                },
            revents: 0,
        };
        // SAFETY: a live socket and one writable poll descriptor.
        if unsafe { libc::poll(&mut descriptor, 1, 20) } < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(io::Error::last_os_error().to_string());
        }
        if sent < output.len() && descriptor.revents & libc::POLLOUT != 0 {
            match socket.write(&output[sent..]) {
                Ok(0) => return Err("socket write closed".into()),
                Ok(count) => {
                    sent += count;
                    client.queued.fetch_sub(count, Ordering::Relaxed);
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                Err(error) => return Err(error.to_string()),
            }
        }
        if descriptor.revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0 {
            match socket.read(&mut chunk) {
                Ok(0) if input.is_empty() => return Ok(()),
                Ok(0) => return Err("truncated JSON record".into()),
                Ok(count) => {
                    input.extend_from_slice(&chunk[..count]);
                    while let Some(end) = memchr::memchr(b'\n', &input) {
                        if end >= client.limit() {
                            return Err("incoming record too large".into());
                        }
                        let message = serde_json::from_slice(&input[..end])
                            .map_err(|error| error.to_string())?;
                        client.message(message)?;
                        input.drain(..end + 1);
                    }
                    if input.len() >= client.limit() {
                        return Err("incoming record too large".into());
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                Err(error) => return Err(error.to_string()),
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::protocol::Control;
    use super::*;
    use std::io::BufRead;
    use std::path::Path;

    fn connection() -> (Connection, UnixStream) {
        let (viewer, controller) = UnixStream::pair().unwrap();
        let connection = Connection::from_socket(viewer).unwrap();
        let control = protocol::decode_control("session.initialize", &json!({
            "version":1,"providers":[{"id":"cards","schemes":["vfs"],"scopes":["vfs://cards"],"capabilities":["read","resolve","list"]}],"limits":{"record_bytes":MAX_RECORD,"pending_requests":MAX_PENDING}
        })).unwrap();
        let Control::Initialize(configuration) = control else {
            panic!("initialization");
        };
        connection
            .client
            .initialize(configuration, "", Value::Null)
            .unwrap();
        (connection, controller)
    }
    fn request(reader: &mut impl BufRead) -> Value {
        let mut record = String::new();
        reader.read_line(&mut record).unwrap();
        serde_json::from_str(&record).unwrap()
    }
    fn reply(socket: &mut UnixStream, request: &Value, result: Value) {
        writeln!(
            socket,
            "{}",
            json!({"jsonrpc":"2.0","id":request["id"],"result":result})
        )
        .unwrap();
    }
    fn read(
        client: Arc<Client>,
        uri: &'static str,
        pin: Option<&'static str>,
    ) -> WorkerJob<Arc<ResourceData>> {
        WorkerJob::spawn("Virtual read", move |permit| {
            client
                .read(permit, uri, pin)
                .map_err(|error| error.to_string())
        })
    }

    #[test]
    fn versioned_resources_share_exact_snapshots_without_file_authority() {
        let (connection, mut controller) = connection();
        let mut reader = io::BufReader::new(controller.try_clone().unwrap());
        let first = read(connection.client.clone(), "vfs://cards/a.org", None);
        let request_a = request(&mut reader);
        reply(
            &mut controller,
            &request_a,
            json!({"uri":"vfs://cards/a.org","revision":"opaque-a","text":"* A\n\u{001b} Raw\n"}),
        );
        let a = first.wait_result().unwrap();
        assert_eq!(a.version.as_deref(), Some("opaque-a"));
        assert_eq!(a.revision, None);
        assert!(a.backing_path.is_none() && a.file_stamp.is_none() && a.producer.is_none());
        assert!(a.text().unwrap().contains('\u{001b}'));
        let second = read(
            connection.client.clone(),
            "vfs://cards/b.org",
            Some("pin-b"),
        );
        let request_b = request(&mut reader);
        assert_eq!(request_b["params"]["revision"], "pin-b");
        reply(
            &mut controller,
            &request_b,
            json!({"uri":"vfs://cards/b.org","revision":"pin-b","text":"* B\n"}),
        );
        let b = second.wait_result().unwrap();
        assert_eq!(b.revision.as_deref(), Some("pin-b"));
        assert_eq!(b.version.as_deref(), Some("pin-b"));
        connection.client.disconnect("fixture disconnected");
        let cached = read(connection.client.clone(), "vfs://cards/a.org", None)
            .wait_result()
            .unwrap();
        assert!(Arc::ptr_eq(&a, &cached));
        assert_ne!(a.text().unwrap(), b.text().unwrap());
    }

    #[test]
    fn navigation_metadata_is_snapshot_policy_without_source_authority() {
        let (connection, mut controller) = connection();
        let mut reader = io::BufReader::new(controller.try_clone().unwrap());
        let first = read(connection.client.clone(), "vfs://cards/packet.org", None);
        let first_request = request(&mut reader);
        reply(
            &mut controller,
            &first_request,
            json!({
                "uri":"vfs://cards/packet.org", "revision":"one", "text":"* Packet\n",
                "navigation":{"directory":"/application/sub", "project_root":"/application"}
            }),
        );
        let original = first.wait_result().unwrap();
        assert_eq!(
            original.navigation.as_ref().unwrap().search_root(),
            Path::new("/application")
        );
        assert!(original.origin.is_none());
        assert!(original.backing_path.is_none() && original.file_stamp.is_none());
        assert!(!original.has_physical_origin());
        assert_eq!(
            original.authority.as_ref().unwrap().path(),
            protocol::virtual_path("vfs://cards/packet.org").unwrap()
        );
        let client = connection.client.clone();
        let fresh = WorkerJob::spawn("Fresh navigation", move |permit| {
            client
                .read_fresh(permit, "vfs://cards/packet.org", None, true)
                .map_err(|error| error.to_string())
        });
        let fresh_request = request(&mut reader);
        reply(
            &mut controller,
            &fresh_request,
            json!({
                "uri":"vfs://cards/packet.org", "revision":"two", "text":"* New packet\n",
                "navigation":{"directory":"/elsewhere"}
            }),
        );
        let replaced = fresh.wait_result().unwrap();
        assert_eq!(
            replaced.navigation.as_ref().unwrap().search_root(),
            Path::new("/elsewhere")
        );
        assert_eq!(
            original.navigation.as_ref().unwrap().search_root(),
            Path::new("/application")
        );
        assert!(!Arc::ptr_eq(&original, &replaced));
        connection.client.disconnect("fixture done");
    }

    #[test]
    fn cancelled_read_removes_ticket_and_late_reply_cannot_fill_cache() {
        let (connection, mut controller) = connection();
        let mut reader = io::BufReader::new(controller.try_clone().unwrap());
        let worker = read(connection.client.clone(), "vfs://cards/a.org", None);
        let original = request(&mut reader);
        drop(worker);
        let cancellation = request(&mut reader);
        assert_eq!(cancellation["method"], "request.cancel");
        assert_eq!(cancellation["params"]["id"], original["id"]);
        assert!(connection.client.pending.lock().unwrap().is_empty());
        reply(
            &mut controller,
            &original,
            json!({"uri":"vfs://cards/a.org","revision":"late","text":"Wrong\n"}),
        );
        let current = read(connection.client.clone(), "vfs://cards/a.org", None);
        let fresh = request(&mut reader);
        assert_ne!(fresh["id"], original["id"]);
        reply(
            &mut controller,
            &fresh,
            json!({"uri":"vfs://cards/a.org","revision":"current","text":"Right\n"}),
        );
        let snapshot = current.wait_result().unwrap();
        assert_eq!(snapshot.version.as_deref(), Some("current"));
        assert_eq!(snapshot.text().unwrap(), "Right\n");
    }

    #[test]
    fn notification_supersedes_inflight_read_without_mutating_pinned_snapshot() {
        let (connection, mut controller) = connection();
        let mut reader = io::BufReader::new(controller.try_clone().unwrap());
        let old = read(connection.client.clone(), "vfs://cards/a.org", None);
        let request_a = request(&mut reader);
        // Calling the same admission method gives deterministic ordering between
        // notification and response, while the actual response uses the socket.
        connection.client.message(json!({"jsonrpc":"2.0","method":"fs.changed","params":{"uri":"vfs://cards/a.org","revision":"new"}})).unwrap();
        reply(
            &mut controller,
            &request_a,
            json!({"uri":"vfs://cards/a.org","revision":"old","text":"Old\n"}),
        );
        assert!(old.wait_result().err().unwrap().contains("superseded"));
        assert!(connection
            .client
            .resources
            .lock()
            .unwrap()
            .values()
            .all(|slot| slot.snapshot.is_none()));
    }

    #[test]
    fn unsupported_requests_report_errors_without_disconnect_or_admission() {
        let (connection, controller) = connection();
        let mut reader = io::BufReader::new(controller);
        connection
            .client
            .message(
                json!({"jsonrpc":"2.0","id":"controller:bad","method":"ui.unknown","params":{}}),
            )
            .unwrap();
        let response = request(&mut reader);
        assert_eq!(response["error"]["code"], -32601);
        assert!(connection.client.connected.load(Ordering::Acquire));
        assert!(connection.client.admitted.lock().unwrap().is_empty());
        connection
            .client
            .message(json!({"jsonrpc":"2.0","method":"unknown.notification"}))
            .unwrap();
        assert!(!connection.client.needs_poll());
    }

    #[test]
    fn outstanding_commands_remain_bounded_after_the_queue_is_drained() {
        let (connection, controller) = connection();
        let mut reader = io::BufReader::new(controller);
        for number in 0..MAX_CONTROL {
            let id = format!("controller:{number}");
            connection
                .client
                .message(json!({"jsonrpc":"2.0","id":id,"method":"session.snapshot"}))
                .unwrap();
            assert_eq!(connection.client.take().unwrap().id, id);
        }
        connection
            .client
            .message(
                json!({"jsonrpc":"2.0","id":"controller:overflow","method":"session.snapshot"}),
            )
            .unwrap();
        assert_eq!(request(&mut reader)["error"]["code"], -32003);
        assert_eq!(
            connection.client.admitted.lock().unwrap().len(),
            MAX_CONTROL
        );
        assert!(!connection.client.needs_poll());
    }

    #[test]
    fn reversed_same_resource_replies_cannot_overwrite_a_newer_snapshot() {
        let (connection, mut controller) = connection();
        let mut reader = io::BufReader::new(controller.try_clone().unwrap());
        let older = read(connection.client.clone(), "vfs://cards/a.org", None);
        let old_request = request(&mut reader);
        let newer = read(connection.client.clone(), "vfs://cards/a.org", None);
        let new_request = request(&mut reader);
        reply(
            &mut controller,
            &new_request,
            json!({"uri":"vfs://cards/a.org","revision":"new","text":"New\n"}),
        );
        let installed = newer.wait_result().unwrap();
        reply(
            &mut controller,
            &old_request,
            json!({"uri":"vfs://cards/a.org","revision":"old","text":"Old\n"}),
        );
        assert!(older.wait_result().err().unwrap().contains("superseded"));
        let cached = read(connection.client.clone(), "vfs://cards/a.org", None)
            .wait_result()
            .unwrap();
        assert!(Arc::ptr_eq(&installed, &cached));
    }

    #[test]
    fn operation_deadline_bounds_service_requests_and_initialization() {
        let (connection, _controller) = connection();
        *connection.client.configuration.lock().unwrap() = None;
        let client = connection.client.clone();
        let service = WorkerJob::spawn_service("Deadline fixture", move |permit| {
            assert_eq!(permit.deadline(), None);
            let mut operation = Operation::new(permit);
            operation.deadline = Instant::now();
            assert!(client
                .provider(&operation, "vfs://cards/a.org", false)
                .unwrap_err()
                .to_string()
                .contains("timed out"));
            assert!(client
                .request_operation(&operation, "fs.read", Value::Null)
                .unwrap_err()
                .to_string()
                .contains("timed out"));
            assert!(client.pending.lock().unwrap().is_empty());
            Ok(())
        });
        service.wait_result().unwrap();
    }

    #[test]
    fn cancelled_owner_cannot_receive_a_cached_snapshot() {
        let (connection, _controller) = connection();
        let key = ("vfs://cards/a.org".to_owned(), None);
        connection.client.resources.lock().unwrap().insert(
            key,
            Slot {
                generation: 1,
                observed: Arc::default(),
                canonical: None,
                snapshot: Some(ResourceData::from_backend(
                    b"Cached\n".to_vec(),
                    None,
                    "cached".into(),
                )),
            },
        );
        let (ready, started) = mpsc::channel();
        let (resume, resumed) = mpsc::channel();
        let (done, completed) = mpsc::channel();
        let client = connection.client.clone();
        let reader = WorkerJob::spawn("Cached read", move |permit| {
            ready.send(()).unwrap();
            resumed.recv().unwrap();
            let error = client
                .read(permit, "vfs://cards/a.org", None)
                .err()
                .unwrap();
            assert!(error.to_string().contains("cancelled"));
            done.send(()).unwrap();
            Ok(())
        });
        started.recv().unwrap();
        drop(reader);
        resume.send(()).unwrap();
        completed.recv().unwrap();
    }

    #[test]
    fn warm_control_readiness_allocates_nothing() {
        let (connection, _controller) = connection();
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..1000 {
                assert!(!connection.client.needs_poll());
                assert!(connection.client.take().is_none());
            }
        });
        assert_eq!(allocations, 0);
    }
    #[test]
    fn canonical_aliases_share_newest_snapshot_and_change_stamp() {
        let (connection, mut controller) = connection();
        let mut reader = io::BufReader::new(controller.try_clone().unwrap());
        let older = read(connection.client.clone(), "vfs://cards/C252", None);
        let old = request(&mut reader);
        let newer = read(
            connection.client.clone(),
            "vfs://cards/C252/index.org",
            None,
        );
        let new = request(&mut reader);
        reply(
            &mut controller,
            &new,
            json!({"uri":"vfs://cards/C252/index.org","canonical_uri":"vfs://cards/C252/index.org",
            "revision":"new","mime":"text/org","text":"* Current\n","origin":{"path":"/project/notes/C252/index.org","cwd":"/project/notes/C252","repository":null}}),
        );
        let accepted = newer.wait_result().unwrap();
        reply(
            &mut controller,
            &old,
            json!({"uri":"vfs://cards/C252","canonical_uri":"vfs://cards/C252/index.org","revision":"old","text":"* Old\n"}),
        );
        assert!(older.wait_result().err().unwrap().contains("superseded"));
        assert!(accepted.origin.as_ref().unwrap().repository.is_none());
        assert!(std::ptr::eq(
            crate::mode::mode_for_resource(accepted.authority.as_ref().unwrap().path(), &accepted)
                .unwrap(),
            &crate::mode::ORG_MODE
        ));
        let alias = read(connection.client.clone(), "vfs://cards/C252", None);
        let alias_request = request(&mut reader);
        reply(
            &mut controller,
            &alias_request,
            json!({"uri":"vfs://cards/C252","canonical_uri":"vfs://cards/C252/index.org","revision":"new","text":"* Current\n"}),
        );
        let alias = alias.wait_result().unwrap();
        let cached = read(
            connection.client.clone(),
            "vfs://cards/C252/index.org",
            None,
        )
        .wait_result()
        .unwrap();
        assert!(Arc::ptr_eq(&alias, &cached));
        connection.client.message(json!({"jsonrpc":"2.0","method":"fs.changed","params":{"uri":"vfs://cards/C252/index.org","revision":"next"}})).unwrap();
        assert_eq!(accepted.authority.as_ref().unwrap().current(), Some(false));
        assert_eq!(alias.authority.as_ref().unwrap().current(), Some(false));
    }
    #[test]
    fn immutable_registration_is_available_during_configuration_contention() {
        let (connection, _controller) = connection();
        let _held = connection.client.configuration.lock().unwrap();
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..1024 {
                assert!(connection.client.accepts("vfs://cards/a.org"));
                assert!(!connection.client.accepts("cards:C252"));
            }
        });
        assert_eq!(allocations, 0);
    }
}
