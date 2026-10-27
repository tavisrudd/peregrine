//! Bounded nonblocking socket service and worker-only resource requests.
use super::protocol::{self, Configuration, Request};
use crate::platform::net::UnixStream;
use crate::resource::ResourceData;
use crate::worker::{WorkerJob, WorkerPermit};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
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
    /// Stamp from `Client::next` of the latest read; orders eviction.
    last_used: u64,
    /// Reads in flight; a slot with pending reads is never evicted.
    pending: u32,
}

/// Decrements a slot's pending-read count when a read ends, however it ends.
struct PendingRead {
    client: Arc<Client>,
    key: Key,
}

impl Drop for PendingRead {
    fn drop(&mut self) {
        if let Some(slot) = self.client.resources.lock().unwrap().get_mut(&self.key) {
            slot.pending = slot.pending.saturating_sub(1);
        }
    }
}

/// Evicts the least recently used slot nothing else refers to, so a long
/// session keeps opening resources under the cap. A slot is kept while a read
/// is in flight or while a buffer holds its snapshot (the snapshot's
/// authority tracks `fs.changed` through the slot). Returns false when every
/// slot is in use.
fn evict_unused(resources: &mut HashMap<Key, Slot>) -> bool {
    let victim = resources
        .iter()
        .filter(|(_, slot)| {
            slot.pending == 0
                && slot.snapshot.as_ref().map_or_else(
                    || {
                        // An uncached snapshot still owns its change stamp. Keep
                        // its slot while an authority outside the map holds it.
                        let in_map = resources
                            .values()
                            .filter(|other| Arc::ptr_eq(&other.observed, &slot.observed))
                            .count();
                        Arc::strong_count(&slot.observed) == in_map
                    },
                    |snapshot| {
                        let in_map = resources
                            .values()
                            .filter(|other| {
                                other
                                    .snapshot
                                    .as_ref()
                                    .is_some_and(|other| Arc::ptr_eq(other, snapshot))
                            })
                            .count();
                        Arc::strong_count(snapshot) == in_map
                    },
                )
        })
        .min_by_key(|(_, slot)| slot.last_used)
        .map(|(key, _)| key.clone());
    victim.is_some_and(|key| resources.remove(&key).is_some())
}

/// Unique text reachable from the bounded map, optionally including a candidate.
/// Each entry has at most one producer original: nested contexts are rejected.
/// The extra candidate is private until its admission under the resource lock.
fn retained_snapshot_bytes<'a>(
    snapshots: impl IntoIterator<Item = &'a Arc<ResourceData>>,
) -> usize {
    let mut seen: [Option<&Arc<ResourceData>>; 2 * (MAX_RESOURCES + 1)] =
        [None; 2 * (MAX_RESOURCES + 1)];
    let mut used = 0;
    let mut bytes = 0usize;
    for snapshot in snapshots {
        let original = snapshot
            .producer
            .as_ref()
            .map(|context| &context.document.resource);
        for resource in std::iter::once(snapshot).chain(original) {
            if seen[..used]
                .iter()
                .flatten()
                .any(|prior| Arc::ptr_eq(prior, resource))
            {
                continue;
            }
            seen[used] = Some(resource);
            used += 1;
            bytes = bytes.saturating_add(resource.bytes.len());
        }
    }
    bytes
}

fn cache_snapshot(
    resources: &mut HashMap<Key, Slot>,
    key: &Key,
    canonical: &Key,
    snapshot: &Arc<ResourceData>,
) {
    // Replacement releases both target references before sizing the resulting
    // cache. Other aliases can still retain the previous snapshot.
    for target in [key, canonical] {
        resources
            .get_mut(target)
            .expect("registered resource")
            .snapshot = None;
    }
    if retained_snapshot_bytes([snapshot]) > MAX_CACHED_BYTES {
        return;
    }
    if retained_snapshot_bytes(
        resources
            .values()
            .filter_map(|slot| slot.snapshot.as_ref())
            .chain(std::iter::once(snapshot)),
    ) > MAX_CACHED_BYTES
    {
        for slot in resources.values_mut() {
            slot.snapshot = None;
        }
    }
    for target in [key, canonical] {
        resources
            .get_mut(target)
            .expect("registered resource")
            .snapshot = Some(snapshot.clone());
    }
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
/// Record controller ingress that is not a reply to one of our requests as a
/// Socket event, naming its method and, when it has one, its resource.
fn cause(id: crate::event_trace::EventId, method: &'static str, uri: Option<&str>) {
    for record in cause_records(id, method, uri).into_iter().flatten() {
        crate::event_trace::emit(record);
    }
}
fn cause_records(
    id: crate::event_trace::EventId,
    method: &'static str,
    uri: Option<&str>,
) -> [Option<crate::event_trace::Record>; 2] {
    [
        Some(crate::event_trace::Record::Attribute {
            context: crate::event_trace::Context::root(id),
            key: "ov.event.reason",
            value: crate::event_trace::AttributeValue::Text(method),
        }),
        uri.map(|uri| {
            crate::event_trace::resource_record(
                id,
                crate::event_trace::ResourceRole::RequestedDestination,
                uri.as_bytes(),
            )
        }),
    ]
}
/// Stage names for our requests, so a waiting worker's span names its method.
fn request_stage(method: &'static str) -> &'static str {
    match method {
        "fs.read" => "controller fs.read",
        "fs.resolve" => "controller fs.resolve",
        "fs.list" => "controller fs.list",
        _ => "controller request",
    }
}

/// Controller requests retain independent causes until their UI handler admits
/// them; unrelated socket notifications use the coalesced wake slots instead.
pub(crate) struct QueuedControl {
    pub(crate) request: Request,
    pub(crate) context: Option<crate::event_trace::Context>,
    pub(crate) started: Instant,
}
impl QueuedControl {
    fn new(request: Request) -> Self {
        let started = Instant::now();
        let context = crate::event_trace::enabled().then(|| {
            let id = crate::event_trace::new_event_id();
            crate::event_trace::emit(crate::event_trace::Record::EventStarted {
                id,
                origin: crate::event_trace::Origin::Socket,
                at: started,
            });
            let uri = match &request.control {
                protocol::Control::Open { uri, .. } if !uri.is_empty() => Some(uri.as_str()),
                _ => None,
            };
            cause(id, request.control.method(), uri);
            crate::event_trace::Context::root(id)
        });
        Self {
            request,
            context,
            started,
        }
    }

    fn finish(&self, outcome: crate::event_trace::Outcome) {
        if let Some(context) = self.context {
            crate::event_trace::emit(crate::event_trace::Record::EventEnded {
                class: crate::event_trace::EventClass::Interaction,
                id: context.event_id,
                origin: crate::event_trace::Origin::Socket,
                outcome,
                started: self.started,
                ended: Instant::now(),
                first_response: None,
            });
            crate::event_trace::flush();
        }
    }
}

pub(crate) struct Client {
    pub(crate) epoch: String,
    outgoing: mpsc::SyncSender<Vec<u8>>,
    outgoing_wake: UnixStream,
    queued: AtomicUsize,
    controls: crate::worker::UiSender<QueuedControl>,
    ready: Mutex<crate::worker::UiReceiver<QueuedControl>>,
    controls_waiting: AtomicUsize,
    changes: crate::worker::UiSender<()>,
    changed: Mutex<crate::worker::UiReceiver<()>>,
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
        if cfg!(all(target_os = "wasi", target_vendor = "wasmer")) {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "inherited controller sockets are unavailable in the browser demo",
            ));
        }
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
        let (outgoing_wake, wake_reader) = UnixStream::pair()?;
        outgoing_wake.set_nonblocking(true)?;
        wake_reader.set_nonblocking(true)?;
        let (controls, ready) =
            crate::worker::ui_sync_channel(MAX_CONTROL, crate::wake::CONTROLLER_RESULTS);
        let (changes, changed) = crate::worker::ui_sync_channel(1, crate::wake::CONTROLLER_RESULTS);
        let client = Arc::new(Client {
            epoch: super::discriminator("e"),
            outgoing: send,
            outgoing_wake,
            queued: AtomicUsize::new(0),
            controls,
            ready: Mutex::new(ready),
            controls_waiting: AtomicUsize::new(0),
            changes,
            changed: Mutex::new(changed),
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
            let result = pump(socket, outgoing, wake_reader, &service, permit);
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
    fn socket_event(&self, method: &'static str, uri: Option<&str>) {
        if let Some(id) = crate::wake::record_origin(crate::event_trace::Origin::Socket) {
            cause(id, method, uri);
            crate::event_trace::flush();
        }
        let _ = self.changes.try_publish(());
    }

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
        // Queue first, then wake the poll. A full wake socket already represents
        // pending output; producers never wait for the transport worker.
        loop {
            match (&self.outgoing_wake).write(&[1]) {
                Ok(_) => break,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error.to_string()),
            }
        }
        Ok(())
    }
    fn error(&self, id: &Value, code: i32, message: &str) -> Result<(), String> {
        self.send(json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}}))
    }
    fn disconnect(&self, reason: &str) {
        let _independent = crate::event_trace::without_context();
        self.connected.store(false, Ordering::Release);
        for (_, pending) in self.pending.lock().unwrap().drain() {
            let _ = pending.try_send(Err(reason.to_owned()));
        }
        self.socket_event("controller disconnected", None);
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
        self.controls_waiting.load(Ordering::Acquire) != 0 || self.changes.has_pending()
    }
    pub(crate) fn take(&self) -> Option<QueuedControl> {
        if self.changes.has_pending() {
            if let Ok(changed) = self.changed.try_lock() {
                let _ = changed.try_recv();
            }
        }
        if !self.needs_poll() {
            return None;
        }
        let request = self.ready.try_lock().ok()?.try_recv().ok()?;
        self.controls_waiting.fetch_sub(1, Ordering::Release);
        Some(request)
    }

    pub(crate) fn initialize_for_print(&self) -> io::Result<()> {
        let queued = self
            .ready
            .lock()
            .unwrap()
            .recv_timeout(std::time::Duration::from_secs(10))
            .map_err(|error| io::Error::other(format!("provider initialization: {error}")))?;
        self.controls_waiting.fetch_sub(1, Ordering::Release);
        let request = &queued.request;
        let protocol::Control::Initialize(configuration) = &request.control else {
            queued.finish(crate::event_trace::Outcome::Failed);
            return Err(io::Error::other(
                "printing requires provider initialization",
            ));
        };
        let result = self
            .initialize(
                configuration.clone(),
                &request.id,
                json!({
                    "connection": self.epoch,
                    "mode": "print",
                }),
            )
            .map_err(io::Error::other);
        queued.finish(if result.is_ok() {
            crate::event_trace::Outcome::NoChange
        } else {
            crate::event_trace::Outcome::Failed
        });
        result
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
        // Each admitted controller message is independent of pump startup.
        let _independent = crate::event_trace::without_context();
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
                if let Some(initial) = configuration
                    .as_ref()
                    .and_then(|config| config.initial_resource.as_ref())
                {
                    if initial.uri == uri || initial.canonical == uri {
                        let mut data = initial.data.lock().unwrap();
                        if !revision.as_deref().is_some_and(|revision| {
                            data.as_ref().and_then(|row| row["revision"].as_str()) == Some(revision)
                        }) {
                            *data = None;
                        }
                    }
                }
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
                self.socket_event("fs.changed", Some(uri.as_str()));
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
            if let Err(error) = self.controls.try_publish(QueuedControl::new(Request {
                id: id.clone(),
                control,
            })) {
                let (mpsc::TrySendError::Full(queued) | mpsc::TrySendError::Disconnected(queued)) =
                    error;
                queued.finish(crate::event_trace::Outcome::InputDropped);
                self.controls_waiting.fetch_sub(1, Ordering::Release);
                self.admitted.lock().unwrap().remove(&id);
                return if id.is_empty() {
                    Ok(())
                } else {
                    self.error(&json!(id), -32003, "controller command queue full")
                };
            }
            crate::event_trace::flush();
            return Ok(());
        }
        let id = message["id"].as_str().ok_or("missing response ID")?;
        if !id.starts_with("ov:")
            || message.get("result").is_some() == message.get("error").is_some()
        {
            return Err("invalid response envelope".into());
        }
        let pending = self.pending.lock().unwrap().remove(id);
        if let Some(pending) = pending {
            let result = message.get("error").map_or_else(
                || Ok(message["result"].clone()),
                |error| Err(error.to_string()),
            );
            // The waiting worker owns the request's causal context and its
            // round-trip stage; a reply is transport, not new ingress.
            let _ = pending.try_send(result);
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
        method: &'static str,
        params: Value,
    ) -> io::Result<Value> {
        operation.check()?;
        let mut stage = crate::event_trace::stage(request_stage(method));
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
        if let Some(stage) = stage.as_mut() {
            stage.set_status(if result.is_ok() {
                crate::event_trace::Status::Ok
            } else {
                crate::event_trace::Status::Error
            });
        }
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
        if uri == target {
            if let Some(initial) = self
                .registration
                .get()
                .and_then(|config| config.initial_resource.as_ref())
            {
                if initial.uri == uri && initial.data.lock().unwrap().is_some() {
                    return Ok(json!({"uri":initial.canonical}));
                }
            }
        }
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
        let (generation, initial_result, _pending) = {
            let mut resources = self.resources.lock().unwrap();
            if !resources.contains_key(&key)
                && resources.len() >= MAX_RESOURCES
                && !evict_unused(&mut resources)
            {
                return Err(io::Error::other("too many virtual resources"));
            }
            let stamp = self.next.fetch_add(1, Ordering::Relaxed);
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
                    let snapshot = snapshot.clone();
                    let canonical = resources
                        .get(&key)
                        .and_then(|slot| slot.canonical.clone())
                        .map(|canonical| (canonical, key.1.clone()));
                    for used in [Some(key.clone()), canonical].into_iter().flatten() {
                        if let Some(slot) = resources.get_mut(&used) {
                            slot.last_used = stamp;
                        }
                    }
                    return Ok(snapshot);
                }
            }
            let slot = resources.entry(key.clone()).or_default();
            slot.last_used = stamp;
            slot.pending += 1;
            slot.generation = self.next.fetch_add(1, Ordering::Relaxed);
            // Take the launch envelope under the same lock as generation assignment
            // and fs.changed, so old bytes cannot acquire a post-change generation.
            let initial = self
                .registration
                .get()
                .and_then(|config| config.initial_resource.as_ref())
                .filter(|initial| (initial.uri == uri || initial.canonical == uri) && pin.is_none())
                .and_then(|initial| {
                    let data = initial.data.lock().unwrap().take();
                    if data.is_some() {
                        // Canonical changes must also supersede an alias while its
                        // producer context or ordinary snapshot preparation is pending.
                        slot.canonical = Some(initial.canonical.clone());
                    }
                    data
                })
                .map(|mut result| {
                    result["uri"] = json!(uri);
                    result
                });
            let generation = slot.generation;
            // Released on every exit below. It locks `resources` when dropped,
            // so it must outlive the `resources` guards of later blocks.
            let pending = PendingRead {
                client: self.clone(),
                key: key.clone(),
            };
            (generation, initial.filter(|_| !fresh), Some(pending))
        };
        let provider = self.provider(operation, uri, false)?;
        let mut parameters = json!({"connection":self.epoch,"provider":provider,"uri":uri});
        if let Some(pin) = pin {
            parameters["revision"] = json!(pin);
        }
        let result = match initial_result {
            Some(result) => result,
            None => self.request_operation(operation, "fs.read", parameters)?,
        };
        if result["uri"].as_str() != Some(uri) {
            return Err(io::Error::other("fs.read returned a different URI"));
        }
        let version = protocol::field(&result, "revision", 256).map_err(io::Error::other)?;
        let text = result["text"]
            .as_str()
            .ok_or_else(|| io::Error::other("fs.read needs text"))?;
        if text.len() > protocol::MAX_SNAPSHOT_TEXT_BYTES {
            return Err(io::Error::other("fs.read text exceeds snapshot limit"));
        }
        let bytes = text.as_bytes().to_vec();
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
        if !resources.contains_key(&canonical_key)
            && resources.len() >= MAX_RESOURCES
            && !evict_unused(&mut resources)
        {
            return Err(io::Error::other("too many canonical resources"));
        }
        let canonical_slot = resources.entry(canonical_key.clone()).or_default();
        canonical_slot.last_used = self.next.fetch_add(1, Ordering::Relaxed);
        let observed = canonical_slot.observed.clone();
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
            .map(|name| Arc::from(ov_text::sanitize_label(name).as_ref()));
        slot.canonical = Some(canonical.clone());
        let canonical_slot = resources.get_mut(&canonical_key).expect("canonical slot");
        canonical_slot.generation = generation;
        canonical_slot.canonical = Some(canonical);
        cache_snapshot(&mut resources, &key, &canonical_key, &snapshot);
        Ok(snapshot)
    }
}

#[derive(Debug, Default)]
struct FramingStats {
    #[cfg(test)]
    searched_bytes: usize,
    #[cfg(test)]
    compactions: usize,
}

struct RecordInput {
    bytes: Vec<u8>,
    search_from: usize,
    record_start: usize,
}

impl RecordInput {
    fn new() -> Self {
        Self {
            bytes: Vec::with_capacity(8192),
            search_from: 0,
            record_start: 0,
        }
    }

    fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    /// Append one socket read, dispatch complete records, and compact once.
    fn read(
        &mut self,
        bytes: &[u8],
        limit: usize,
        mut handle: impl FnMut(Value) -> Result<(), String>,
    ) -> Result<FramingStats, String> {
        self.bytes.extend_from_slice(bytes);
        #[cfg(test)]
        let mut stats = FramingStats::default();
        #[cfg(not(test))]
        let stats = FramingStats::default();
        while self.search_from < self.bytes.len() {
            let remaining = &self.bytes[self.search_from..];
            let Some(relative_end) = memchr::memchr(b'\n', remaining) else {
                #[cfg(test)]
                {
                    stats.searched_bytes += remaining.len();
                }
                self.search_from = self.bytes.len();
                break;
            };
            #[cfg(test)]
            {
                stats.searched_bytes += relative_end + 1;
            }
            let end = self.search_from + relative_end;
            if end - self.record_start >= limit {
                return Err("incoming record too large".into());
            }
            let message = serde_json::from_slice(&self.bytes[self.record_start..end])
                .map_err(|error| error.to_string())?;
            handle(message)?;
            self.record_start = end + 1;
            self.search_from = self.record_start;
        }

        if self.record_start > 0 {
            self.bytes.drain(..self.record_start);
            self.search_from -= self.record_start;
            self.record_start = 0;
            #[cfg(test)]
            {
                stats.compactions = 1;
            }
        }
        if self.bytes.len() >= limit {
            return Err("incoming record too large".into());
        }
        Ok(stats)
    }
}

fn pump(
    mut socket: UnixStream,
    outgoing: mpsc::Receiver<Vec<u8>>,
    mut wake_reader: UnixStream,
    client: &Client,
    permit: &WorkerPermit,
) -> Result<(), String> {
    let mut input = RecordInput::new();
    let mut output = Vec::new();
    let mut sent = 0;
    let mut chunk = [0; 8192];
    let mut wake_bytes = [0; 256];
    while !permit.cancelled() {
        if sent == output.len() {
            output.clear();
            sent = 0;
            if let Ok(record) = outgoing.try_recv() {
                output = record;
            }
        }
        let mut descriptors = [
            libc::pollfd {
                fd: socket.as_raw_fd(),
                events: libc::POLLIN
                    | if sent < output.len() {
                        libc::POLLOUT
                    } else {
                        0
                    },
                revents: 0,
            },
            libc::pollfd {
                fd: wake_reader.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        // SAFETY: two live sockets and their writable poll descriptors.
        if unsafe { libc::poll(descriptors.as_mut_ptr(), descriptors.len() as _, 20) } < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(io::Error::last_os_error().to_string());
        }
        if descriptors[1].revents & libc::POLLIN != 0 {
            loop {
                match wake_reader.read(&mut wake_bytes) {
                    Ok(0) => return Err("outgoing wake closed".into()),
                    Ok(_) => {}
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(error) => return Err(error.to_string()),
                }
            }
        }
        let descriptor = &descriptors[0];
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
                    input.read(&chunk[..count], client.limit(), |message| {
                        client.message(message)
                    })?;
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                Err(error) => return Err(error.to_string()),
            }
        }
    }
    Ok(())
}

#[cfg(test)]
pub(super) fn test_connection(initial: Option<Value>) -> (Connection, UnixStream) {
    tests::connection_with_initial(initial)
}

#[cfg(test)]
mod tests {
    use super::protocol::Control;
    use super::*;
    use std::io::BufRead;
    use std::path::Path;

    fn connection() -> (Connection, UnixStream) {
        connection_with_initial(None)
    }
    pub(super) fn connection_with_initial(initial: Option<Value>) -> (Connection, UnixStream) {
        let (viewer, controller) = UnixStream::pair().unwrap();
        controller
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let connection = Connection::from_socket(viewer).unwrap();
        let mut parameters = json!({
            "version":1,"providers":[{"id":"cards","schemes":["vfs"],"scopes":["vfs://cards"],"capabilities":["read","resolve","list"]}],"limits":{"record_bytes":MAX_RECORD,"pending_requests":MAX_PENDING}
        });
        if let Some(initial) = initial {
            parameters["initial_resource"] = initial;
        }
        let control = protocol::decode_control("session.initialize", &parameters).unwrap();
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

    fn fragmented_record_work(size: usize) -> (usize, usize) {
        const FRAGMENT: usize = 8 * 1024;
        let mut record = br#"{"text":""#.to_vec();
        record.resize(size - 2, b'x');
        record.extend_from_slice(b"\"}");
        assert_eq!(record.len(), size);
        record.push(b'\n');

        let mut input = RecordInput::new();
        let mut searched = 0;
        let mut records = 0;
        for fragment in record.chunks(FRAGMENT) {
            let stats = input
                .read(fragment, size + 1, |value| {
                    assert_eq!(value["text"].as_str().unwrap().len(), size - 11);
                    records += 1;
                    Ok(())
                })
                .unwrap();
            searched += stats.searched_bytes;
            assert!(stats.compactions <= 1);
        }
        assert_eq!(records, 1);
        assert!(input.is_empty());
        (searched, record.len())
    }

    #[test]
    fn fragmented_socket_record_search_scales_linearly() {
        const LENGTH: usize = 512 * 1024;
        let (small_searched, small_len) = fragmented_record_work(LENGTH);
        let (large_searched, large_len) = fragmented_record_work(2 * LENGTH);
        assert_eq!(small_searched, small_len);
        assert_eq!(large_searched, large_len);
        assert_eq!(large_searched, 2 * small_searched - 1);
    }

    #[test]
    fn socket_records_compact_once_per_read_and_keep_size_limits() {
        let mut input = RecordInput::new();
        let mut records = Vec::new();
        let bytes = b"{\"n\":1}\n{\"n\":2}\n";
        let stats = input
            .read(bytes, 64, |value| {
                records.push(value);
                Ok(())
            })
            .unwrap();
        assert_eq!(records, [json!({"n": 1}), json!({"n": 2})]);
        assert_eq!(stats.searched_bytes, bytes.len());
        assert_eq!(stats.compactions, 1);
        assert!(input.is_empty());

        for oversized in [b"{\"n\":123456}\n".as_slice(), b"12345678"] {
            let mut input = RecordInput::new();
            assert_eq!(
                input.read(oversized, 8, |_| Ok(())).unwrap_err(),
                "incoming record too large"
            );
        }
    }

    fn launch_resource() -> Value {
        json!({
            "uri":"vfs://cards/launch", "canonical_uri":"vfs://cards/launch.org",
            "revision":"launch-version", "text":"* Launch\n", "mime":"text/org",
            "navigation":{"directory":"/application/sub", "project_root":"/application"}
        })
    }

    #[test]
    fn queued_control_retains_its_own_context_without_allocating_on_transfer() {
        let initiating = crate::event_trace::Context::root(crate::event_trace::new_event_id());
        let handler = crate::event_trace::Context::root(crate::event_trace::new_event_id());
        let queued = QueuedControl {
            request: Request {
                id: "controller:one".to_owned(),
                control: Control::Snapshot,
            },
            context: Some(initiating),
            started: Instant::now(),
        };
        let (send, receive) = mpsc::sync_channel(1);
        let _handler = crate::event_trace::context_guard(handler);
        let ((), allocations) = crate::alloc_count::count_allocations(|| {
            assert!(send.try_send(queued).is_ok());
            let queued = receive.try_recv().unwrap();
            assert_eq!(queued.context, Some(initiating));
            {
                let _context = queued.context.map(crate::event_trace::context_guard);
                assert_eq!(crate::event_trace::current(), Some(initiating));
            }
            assert_eq!(crate::event_trace::current(), Some(handler));
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    fn suppressed_control_admission_keeps_no_trace_context() {
        let request = Request {
            id: String::new(),
            control: Control::Snapshot,
        };
        let _suppression = crate::event_trace::suppress();
        let (queued, allocations) =
            crate::alloc_count::count_allocations(|| QueuedControl::new(request));
        assert!(queued.context.is_none());
        assert_eq!(allocations, 0);
    }

    #[test]
    fn socket_causes_name_the_method_and_resource() {
        use crate::event_trace::{AttributeValue, EventId, Record, ResourceRole};
        let [reason, resource] = cause_records(EventId(7), "fs.changed", Some("vfs://cards/a.org"));
        assert!(matches!(
            reason,
            Some(Record::Attribute {
                key: "ov.event.reason",
                value: AttributeValue::Text("fs.changed"),
                ..
            })
        ));
        assert!(matches!(
            resource,
            Some(Record::Resource {
                id: EventId(7),
                role: ResourceRole::RequestedDestination,
                original_len: 17,
                ..
            })
        ));
        assert!(cause_records(EventId(7), "controller disconnected", None)[1].is_none());
        assert_eq!(
            protocol::Control::Cancel(String::new()).method(),
            "request.cancel"
        );
        assert_eq!(request_stage("fs.resolve"), "controller fs.resolve");
    }

    #[test]
    fn initial_resource_resolves_and_reads_without_rpc_with_live_authority() {
        let (connection, mut controller) = connection_with_initial(Some(launch_resource()));
        let client = connection.client.clone();
        let resolved = WorkerJob::spawn("Launch resolve", move |permit| {
            client
                .resolve(permit, "vfs://cards/launch", "vfs://cards/launch")
                .map_err(|error| error.to_string())
        })
        .wait_result()
        .unwrap();
        assert_eq!(resolved["uri"], "vfs://cards/launch.org");
        let snapshot = read(connection.client.clone(), "vfs://cards/launch.org", None)
            .wait_result()
            .unwrap();
        assert_eq!(snapshot.text().unwrap(), "* Launch\n");
        assert_eq!(snapshot.version.as_deref(), Some("launch-version"));
        assert_eq!(
            snapshot.navigation.as_ref().unwrap().search_root(),
            Path::new("/application")
        );
        assert!(snapshot.origin.is_none() && snapshot.backing_path.is_none());
        let authority = snapshot.authority.as_ref().unwrap();
        assert_eq!(
            authority.path(),
            protocol::virtual_path("vfs://cards/launch.org").unwrap()
        );
        assert_eq!(authority.current(), Some(true));
        controller.set_nonblocking(true).unwrap();
        assert_eq!(
            controller.read(&mut [0; 1]).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        connection
            .client
            .message(json!({"jsonrpc":"2.0", "method":"fs.changed", "params":{
                "uri":"vfs://cards/launch.org", "revision":"new-version"
            }}))
            .unwrap();
        assert_eq!(authority.current(), Some(false));
    }

    #[test]
    fn fresh_read_discards_initial_resource_and_pinned_read_uses_rpc() {
        for pin in [None, Some("different-version")] {
            let (connection, mut controller) = connection_with_initial(Some(launch_resource()));
            let mut reader = io::BufReader::new(controller.try_clone().unwrap());
            let client = connection.client.clone();
            let worker = WorkerJob::spawn("Launch bypass", move |permit| {
                client
                    .read_fresh(permit, "vfs://cards/launch", pin, pin.is_none())
                    .map_err(|error| error.to_string())
            });
            let requested = request(&mut reader);
            assert_eq!(requested["method"], "fs.read");
            assert_eq!(requested["params"]["revision"].as_str(), pin);
            reply(
                &mut controller,
                &requested,
                json!({
                    "uri":"vfs://cards/launch", "canonical_uri":"vfs://cards/launch.org",
                    "revision":pin.unwrap_or("fresh-version"), "text":"* Requested\n"
                }),
            );
            assert_eq!(
                worker.wait_result().unwrap().text().unwrap(),
                "* Requested\n"
            );
            let initial = connection
                .client
                .registration
                .get()
                .unwrap()
                .initial_resource
                .as_ref()
                .unwrap();
            assert_eq!(initial.data.lock().unwrap().is_some(), pin.is_some());
        }
    }

    #[test]
    fn canonical_change_before_initial_read_requires_current_rpc_snapshot() {
        let (connection, mut controller) = connection_with_initial(Some(launch_resource()));
        connection
            .client
            .message(json!({"jsonrpc":"2.0", "method":"fs.changed", "params":{
                "uri":"vfs://cards/launch.org", "revision":"changed-version"
            }}))
            .unwrap();
        let mut reader = io::BufReader::new(controller.try_clone().unwrap());
        let worker = read(connection.client.clone(), "vfs://cards/launch", None);
        let requested = request(&mut reader);
        assert_eq!(requested["method"], "fs.read");
        reply(
            &mut controller,
            &requested,
            json!({
                "uri":"vfs://cards/launch", "canonical_uri":"vfs://cards/launch.org",
                "revision":"changed-version", "text":"* Changed\n"
            }),
        );
        assert_eq!(worker.wait_result().unwrap().text().unwrap(), "* Changed\n");
    }

    #[test]
    fn canonical_change_during_initial_producer_read_cannot_publish_stale_host() {
        let mut initial = launch_resource();
        initial["producer_context"] = json!({"uri":"vfs://cards/context.org"});
        let (connection, mut controller) = connection_with_initial(Some(initial));
        let mut reader = io::BufReader::new(controller.try_clone().unwrap());
        let worker = read(connection.client.clone(), "vfs://cards/launch", None);
        let requested = request(&mut reader);
        assert_eq!(requested["params"]["uri"], "vfs://cards/context.org");
        connection
            .client
            .message(json!({"jsonrpc":"2.0", "method":"fs.changed", "params":{
                "uri":"vfs://cards/launch.org", "revision":"changed-version"
            }}))
            .unwrap();
        reply(
            &mut controller,
            &requested,
            json!({
                "uri":"vfs://cards/context.org", "revision":"context-version", "text":"* Context\n"
            }),
        );
        assert!(worker.wait_result().err().unwrap().contains("superseded"));
        let resources = connection.client.resources.lock().unwrap();
        assert!(resources
            .get(&("vfs://cards/launch".into(), None))
            .unwrap()
            .snapshot
            .is_none());
    }

    #[test]
    fn initial_envelope_metadata_uses_ordinary_read_validation() {
        let mut initial = launch_resource();
        initial["navigation"] = json!({"directory":"relative/path"});
        let (connection, _controller) = connection_with_initial(Some(initial));
        assert!(read(connection.client.clone(), "vfs://cards/launch", None)
            .wait_result()
            .is_err());
        assert!(connection
            .client
            .resources
            .lock()
            .unwrap()
            .values()
            .all(|slot| slot.snapshot.is_none()));
    }

    #[test]
    fn queued_output_records_drain_in_order_without_controller_input() {
        let (connection, controller) = connection();
        for index in 0..8 {
            connection.client.send(json!({"sequence":index})).unwrap();
        }
        let mut reader = io::BufReader::new(controller);
        for index in 0..8 {
            assert_eq!(request(&mut reader)["sequence"], index);
        }
    }

    #[test]
    fn read_reply_rejects_text_above_snapshot_ceiling() {
        let (connection, mut controller) = connection();
        let mut reader = io::BufReader::new(controller.try_clone().unwrap());
        let read_result = read_reply(
            &connection.client,
            &mut controller,
            &mut reader,
            "vfs://cards/oversized",
            json!({"uri":"vfs://cards/oversized", "revision":"r",
                   "text":"x".repeat(protocol::MAX_SNAPSHOT_TEXT_BYTES + 1)}),
        );
        let error = read_result.err().expect("oversized text was accepted");
        assert!(error.contains("snapshot limit"), "{error}");
        assert!(connection
            .client
            .resources
            .lock()
            .unwrap()
            .values()
            .all(|slot| slot.snapshot.is_none()));
    }

    #[test]
    fn alias_snapshot_bytes_are_charged_once_before_another_read() {
        let (connection, mut controller) = connection();
        let mut reader = io::BufReader::new(controller.try_clone().unwrap());
        let read_result = read_reply(
            &connection.client,
            &mut controller,
            &mut reader,
            "vfs://cards/alias",
            json!({"uri":"vfs://cards/alias", "canonical_uri":"vfs://cards/canonical",
                   "revision":"r", "text":"x".repeat(MAX_CACHED_BYTES / 2 + 1)}),
        );
        let held = read_result.unwrap();
        read_through(
            &connection.client,
            &mut controller,
            &mut reader,
            "small",
            None,
        )
        .unwrap();
        let resources = connection.client.resources.lock().unwrap();
        for uri in ["vfs://cards/alias", "vfs://cards/canonical"] {
            assert!(
                resources
                    .get(&(uri.to_owned(), None))
                    .and_then(|slot| slot.snapshot.as_ref())
                    .is_some_and(|snapshot| Arc::ptr_eq(snapshot, &held)),
                "alias sharing evicted a snapshot that fits the byte budget"
            );
        }
    }

    #[test]
    fn snapshot_ceiling_is_inclusive_and_cache_overflow_releases_old_text() {
        let (connection, mut controller) = connection();
        let mut reader = io::BufReader::new(controller.try_clone().unwrap());
        let old = read_through(
            &connection.client,
            &mut controller,
            &mut reader,
            "old",
            None,
        )
        .unwrap();
        let read_result = read_reply(
            &connection.client,
            &mut controller,
            &mut reader,
            "vfs://cards/ceiling",
            json!({"uri":"vfs://cards/ceiling", "revision":"r",
                   "text":"é".repeat(protocol::MAX_SNAPSHOT_TEXT_BYTES / 2)}),
        );
        let accepted = read_result.unwrap();
        assert_eq!(accepted.bytes.len(), protocol::MAX_SNAPSHOT_TEXT_BYTES);
        let resources = connection.client.resources.lock().unwrap();
        assert_eq!(
            retained_snapshot_bytes(resources.values().filter_map(|slot| slot.snapshot.as_ref())),
            MAX_CACHED_BYTES
        );
        assert!(resources
            .get(&("vfs://cards/old".to_owned(), None))
            .unwrap()
            .snapshot
            .is_none());
        assert!(Arc::ptr_eq(
            resources
                .get(&("vfs://cards/ceiling".to_owned(), None))
                .unwrap()
                .snapshot
                .as_ref()
                .unwrap(),
            &accepted
        ));
        drop(resources);
        assert_eq!(
            old.text().unwrap(),
            "* T\n",
            "eviction preserves consumer-owned bytes"
        );
    }

    #[test]
    fn uncached_packet_keeps_its_original_and_change_tracking_under_the_budget() {
        let (connection, mut controller) = connection();
        let mut reader = io::BufReader::new(controller.try_clone().unwrap());
        let job = read(connection.client.clone(), "vfs://cards/packet", None);
        let asked = request(&mut reader);
        reply(
            &mut controller,
            &asked,
            json!({"uri":"vfs://cards/packet", "revision":"r",
                   "text":"p".repeat(MAX_CACHED_BYTES / 2),
                   "producer_context":{"uri":"vfs://cards/original"}}),
        );
        let context = request(&mut reader);
        reply(
            &mut controller,
            &context,
            json!({"uri":"vfs://cards/original", "revision":"r",
                   "text":"o".repeat(MAX_CACHED_BYTES / 2 + 1)}),
        );
        let packet = job.wait_result().unwrap();
        assert_eq!(packet.bytes.len(), MAX_CACHED_BYTES / 2);
        assert_eq!(
            packet
                .producer
                .as_ref()
                .unwrap()
                .document
                .resource
                .bytes
                .len(),
            MAX_CACHED_BYTES / 2 + 1
        );
        {
            let mut resources = connection.client.resources.lock().unwrap();
            assert!(resources
                .get(&("vfs://cards/packet".to_owned(), None))
                .unwrap()
                .snapshot
                .is_none());
            assert_eq!(
                retained_snapshot_bytes(
                    resources.values().filter_map(|slot| slot.snapshot.as_ref())
                ),
                MAX_CACHED_BYTES / 2 + 1
            );
            assert!(
                !evict_unused(&mut resources),
                "live uncached authority lost its slot"
            );
        }
        connection
            .client
            .message(json!({"jsonrpc":"2.0", "method":"fs.changed",
            "params":{"uri":"vfs://cards/packet", "revision":"next"}}))
            .unwrap();
        assert_eq!(packet.authority.as_ref().unwrap().current(), Some(false));
        drop(packet);
        assert!(evict_unused(
            &mut connection.client.resources.lock().unwrap()
        ));
    }

    #[test]
    fn cache_replacement_and_shared_original_accounting_allocate_nothing() {
        let original =
            ResourceData::from_backend(vec![b'o'; MAX_CACHED_BYTES / 2], None, "r".into());
        let mut packet =
            ResourceData::from_backend(vec![b'p'; MAX_CACHED_BYTES / 2], None, "r".into());
        Arc::get_mut(&mut packet).unwrap().producer = Some(Arc::new(crate::producer::Context {
            document: Arc::new(crate::document::origins::Snapshot {
                path: "original.org".into(),
                resource: original.clone(),
            }),
        }));
        let key = ("vfs://cards/packet".to_owned(), None);
        let alias = ("vfs://cards/alias".to_owned(), None);
        let original_key = ("vfs://cards/original".to_owned(), None);
        let mut resources = HashMap::from([
            (key.clone(), Slot::default()),
            (alias.clone(), Slot::default()),
            (original_key.clone(), Slot::default()),
        ]);
        cache_snapshot(&mut resources, &original_key, &original_key, &original);
        cache_snapshot(&mut resources, &alias, &key, &packet);
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            // The canonical/alias pair and the separately cached producer
            // original form exactly one full budget, even on replacement.
            cache_snapshot(&mut resources, &alias, &key, &packet);
            assert_eq!(
                retained_snapshot_bytes(
                    resources.values().filter_map(|slot| slot.snapshot.as_ref())
                ),
                MAX_CACHED_BYTES
            );
        });
        assert_eq!(allocations, 0);
        assert!(resources.values().all(|slot| slot.snapshot.is_some()));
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
            assert_eq!(connection.client.take().unwrap().request.id, id);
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
                last_used: 0,
                pending: 0,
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
    fn read_reply(
        client: &Arc<Client>,
        controller: &mut UnixStream,
        reader: &mut impl BufRead,
        uri: &'static str,
        result: serde_json::Value,
    ) -> Result<Arc<ResourceData>, String> {
        let job = read(client.clone(), uri, None);
        let asked = request(reader);
        reply(controller, &asked, result);
        job.wait_result()
    }
    /// Reads `vfs://cards/{name}` through the fake controller; `canonical`
    /// makes the reply name a different canonical URI.
    fn read_through(
        client: &Arc<Client>,
        controller: &mut UnixStream,
        reader: &mut impl BufRead,
        name: &str,
        canonical: Option<&str>,
    ) -> Result<Arc<ResourceData>, String> {
        let uri: &'static str = Box::leak(format!("vfs://cards/{name}").into_boxed_str());
        let mut result = json!({"uri":uri,"revision":"r","text":"* T\n"});
        if let Some(canonical) = canonical {
            result["canonical_uri"] = json!(format!("vfs://cards/{canonical}"));
        }
        read_reply(client, controller, reader, uri, result)
    }

    #[test]
    fn opening_more_than_the_cap_evicts_unused_resources() {
        let (connection, mut controller) = connection();
        let mut reader = io::BufReader::new(controller.try_clone().unwrap());
        let client = &connection.client;
        let held = read_through(client, &mut controller, &mut reader, "held", None).unwrap();
        for index in 0..MAX_RESOURCES + 10 {
            let name = format!("n{index}");
            read_through(client, &mut controller, &mut reader, &name, None).unwrap();
        }
        let resources = client.resources.lock().unwrap();
        assert!(resources.len() <= MAX_RESOURCES);
        // The referenced resource was never evicted, and still tracks changes.
        let slot = resources
            .get(&("vfs://cards/held".to_owned(), None))
            .expect("referenced slot kept");
        assert!(Arc::ptr_eq(slot.snapshot.as_ref().unwrap(), &held));
        drop(resources);
        client
            .message(json!({"jsonrpc":"2.0","method":"fs.changed","params":{"uri":"vfs://cards/held","revision":"next"}}))
            .unwrap();
        assert_eq!(held.authority.as_ref().unwrap().current(), Some(false));
    }

    #[test]
    fn eviction_keeps_canonical_aliases_resolving() {
        let (connection, mut controller) = connection();
        let mut reader = io::BufReader::new(controller.try_clone().unwrap());
        let client = &connection.client;
        let held = read_through(
            client,
            &mut controller,
            &mut reader,
            "alias",
            Some("alias/index.org"),
        )
        .unwrap();
        for index in 0..MAX_RESOURCES + 10 {
            let name = format!("m{index}");
            read_through(client, &mut controller, &mut reader, &name, None).unwrap();
        }
        // Both the alias and its canonical key still serve the held snapshot.
        for name in ["alias", "alias/index.org"] {
            let uri: &'static str = Box::leak(format!("vfs://cards/{name}").into_boxed_str());
            let cached = read(client.clone(), uri, None).wait_result().unwrap();
            assert!(Arc::ptr_eq(&cached, &held));
        }
        // Once released, the alias pair is evictable and can be read again.
        drop(held);
        for index in 0..MAX_RESOURCES * 2 {
            let name = format!("k{index}");
            read_through(client, &mut controller, &mut reader, &name, None).unwrap();
        }
        let again = read_through(
            client,
            &mut controller,
            &mut reader,
            "alias",
            Some("alias/index.org"),
        );
        assert!(again.is_ok());
    }

    #[test]
    fn referenced_resources_still_hit_the_cap() {
        let (connection, mut controller) = connection();
        let mut reader = io::BufReader::new(controller.try_clone().unwrap());
        let client = &connection.client;
        let mut held = Vec::new();
        for index in 0..MAX_RESOURCES {
            let name = format!("h{index}");
            held.push(read_through(client, &mut controller, &mut reader, &name, None).unwrap());
        }
        let error = read(client.clone(), "vfs://cards/over", None)
            .wait_result()
            .err()
            .unwrap();
        assert!(error.contains("too many virtual resources"));
        assert_eq!(held.len(), MAX_RESOURCES);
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
