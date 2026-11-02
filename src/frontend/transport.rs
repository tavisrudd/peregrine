//! Bounded nonblocking socket service and worker-only resource requests.
use super::protocol::{self, Configuration, Request};
use crate::platform::net::UnixStream;
use crate::resource::ResourceData;
use crate::worker::{WorkerJob, WorkerPermit};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, FromRawFd};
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
            key: "pere.event.reason",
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
        let context = (crate::event_trace::enabled()
            && !matches!(&request.control, protocol::Control::FrameBarrier { .. }))
        .then(|| {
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
    print_mode: AtomicBool,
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
            print_mode: AtomicBool::new(false),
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
        self.print_mode
            .store(result["mode"].as_str() == Some("print"), Ordering::Release);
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
            if matches!(&control, protocol::Control::FrameBarrier { .. })
                && self.print_mode.load(Ordering::Acquire)
            {
                return self.error(&json!(id), -32004, "barrier:unsupported");
            }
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
        if !id.starts_with("pere:")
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
        let id = format!("pere:{}", self.next.fetch_add(1, Ordering::Relaxed));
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
            .map(|name| Arc::from(pere_text::sanitize_label(name).as_ref()));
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
            crate::platform::poll::Slot::new(
                Some(socket.as_fd()),
                libc::POLLIN
                    | if sent < output.len() {
                        libc::POLLOUT
                    } else {
                        0
                    },
            ),
            crate::platform::poll::Slot::new(Some(wake_reader.as_fd()), libc::POLLIN),
        ];
        if let Err(error) = crate::platform::poll::poll(&mut descriptors, 20) {
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error.to_string());
        }
        let socket_events = descriptors[0].revents;
        let wake_events = descriptors[1].revents;
        if wake_events & libc::POLLIN != 0 {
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
        if sent < output.len() && socket_events & libc::POLLOUT != 0 {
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
        if socket_events & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0 {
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
mod tests;
