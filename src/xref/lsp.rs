//! `xref-lsp`: definitions from a language server that already serves the
//! project.
//!
//! A mode names its server through a [`LanguageServer`]: the LSP language
//! ID and a [`Launcher`] that starts a client process and says whether a
//! server is already warm for a project root. The backend attaches only to
//! a warm server, so `M-.` never pays for indexing a project from cold; a
//! missing, cold or empty server passes. Backends run concurrently under the
//! shared xref controller: a definition search's first nonempty definite or
//! mentions result starts a single 250 ms horizon. Definite answers observed
//! through that boundary beat mentions, with backend order within each class;
//! later answers cannot extend the horizon or replace the completed result.
//! A definite answer can return earlier once earlier backends finish. Reference
//! searches have no grace and wait in backend order, retaining the exact list.
//! The controller cancels remaining jobs when it completes; this module's
//! probe, initialization and request budgets are independent upper limits.
//!
//! One connection per project root and language lives for the session. The
//! client process is a [`ServiceChild`], killed with the session. Messages
//! use the LSP base protocol (`Content-Length` framing over standard input
//! and output) with a reader thread that routes responses to waiting
//! requests.

use super::{Answer, Location, Search, XrefBackend, XrefQuery};
use crate::command_name::Name;
use crate::mode::ModeCapabilities as _;
use crate::worker::{ServiceChild, WorkerPermit};
use pere_core::mode::MajorMode;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    hash::{Hash, Hasher},
    io::{self, BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

/// How long the server may take to answer `initialize`.
const INITIALIZE_BUDGET: Duration = Duration::from_secs(2);
/// How long a definition request may take. The first request after a file
/// opens can wait for the server to analyse it.
const DEFINITION_BUDGET: Duration = Duration::from_secs(3);
/// A compact echo hint has a shorter budget than an explicit definition jump.
const HOVER_BUDGET: Duration = Duration::from_secs(2);
/// How long a launcher's readiness check may take.
const PROBE_BUDGET: Duration = Duration::from_secs(1);
/// How long a root with no warm server is not probed again.
const NOT_SERVING_RETRY: Duration = Duration::from_secs(10);
/// How often a waiting request checks for cancellation.
const POLL: Duration = Duration::from_millis(20);
/// A target file larger than this is not read for its snippet.
const SNIPPET_FILE_LIMIT: u64 = 4 << 20;
const HOVER_SOURCE_LIMIT: usize = 16 << 10;
const HOVER_LABEL_LIMIT: usize = 180;

/// `LanguageServer` is the capability key of the language server a mode's buffers ask
/// ([`pere_core::mode::MajorMode::get`]).
impl pere_core::capability::Capability for LanguageServer {
    type Value = Self;
}

/// What a mode tells the backend about its language server.
pub(crate) struct LanguageServer {
    /// The LSP `languageId` of the mode's buffers.
    pub(crate) language_id: &'static str,
    pub(crate) launcher: &'static dyn Launcher,
}

/// How to reach one kind of language server.
pub(crate) trait Launcher: Sync {
    /// The client command, speaking LSP on its standard input and output.
    fn command(&self) -> Command;

    /// Whether a server is already warm for `root`, so that attaching costs
    /// no indexing. Capture failures propagate; an unavailable tool or cold
    /// server returns `Ok(false)`.
    fn serving(&self, root: &Path, permit: &WorkerPermit) -> Result<bool, String>;
}

/// `ra-multiplex`, which shares one rust-analyzer per workspace between
/// clients (an editor's and ours).
pub(crate) struct RaMultiplex;

impl Launcher for RaMultiplex {
    fn command(&self) -> Command {
        let mut command = Command::new("ra-multiplex");
        command.arg("client");
        command
    }

    fn serving(&self, root: &Path, permit: &WorkerPermit) -> Result<bool, String> {
        let mut status = Command::new("ra-multiplex");
        status.arg("status");
        let output = crate::worker::ProcessOutput::optional(permit.run(
            &mut status,
            PROBE_BUDGET,
            1024 * 1024,
        ))
        .map_err(|error| error.to_string())?;
        Ok(output.is_some_and(|output| {
            multiplex_paths(&String::from_utf8_lossy(&output.stdout))
                .any(|path| Path::new(path) == root)
        }))
    }
}

/// The workspace paths in `ra-multiplex status` output, one `path: "…"`
/// line per instance.
fn multiplex_paths(status: &str) -> impl Iterator<Item = &str> {
    status
        .lines()
        .filter_map(|line| line.trim().strip_prefix("path: \"")?.strip_suffix('"'))
}

/// The `core/xref-lsp` backend.
pub(crate) struct Lsp;

impl XrefBackend for Lsp {
    fn name(&self) -> Name {
        Name::core("xref-lsp")
    }

    fn applies(&self, mode: &'static MajorMode) -> bool {
        mode.language_server().is_some()
    }

    fn definitions(&self, query: &XrefQuery, permit: &WorkerPermit) -> Result<Answer, String> {
        locate(Search::Definitions, query, permit)
    }

    fn references(&self, query: &XrefQuery, permit: &WorkerPermit) -> Result<Answer, String> {
        locate(Search::References, query, permit)
    }
}

/// Asks the warm server for `search` at point, passing when it cannot.
fn locate(search: Search, query: &XrefQuery, permit: &WorkerPermit) -> Result<Answer, String> {
    let (Some(server), Some(source), Some(point)) = (
        query.mode.language_server(),
        query.source.as_deref(),
        query.point,
    ) else {
        return Ok(Answer::Pass);
    };
    let Ok(text) = std::str::from_utf8(source) else {
        return Ok(Answer::Pass);
    };
    let Some(session) = session(server, &query.root, permit)? else {
        return Ok(Answer::Pass);
    };
    let targets = session
        .locate(search, server, &query.origin, text, point, permit)
        .unwrap_or_default();
    permit.check()?;
    // Each target file is read once, however many targets it holds.
    let mut files: HashMap<PathBuf, Option<Vec<u8>>> = HashMap::new();
    let locations: Vec<Location> = targets
        .into_iter()
        .map(|(path, line, units)| {
            let raw = if path == query.origin {
                Some(raw_line(text.as_bytes(), line))
            } else {
                let file = files
                    .entry(path.clone())
                    .or_insert_with(|| read_file(&path));
                file.as_deref().map(|file| raw_line(file, line))
            };
            // A file too large to read still lands on its line.
            let raw = raw.unwrap_or_default();
            Location {
                column: (!raw.is_empty()).then(|| unit_column(&raw, units, session.encoding)),
                snippet: display_line(&raw),
                path,
                line,
            }
        })
        .collect();
    Ok(if locations.is_empty() {
        Answer::Pass
    } else {
        Answer::Found(locations)
    })
}

/// Compact point information from the same warm connection used by xref.
/// A missing or cold server and an empty response leave the frame echo alone.
pub(crate) fn hover(
    mode: &'static MajorMode,
    root: &Path,
    origin: &Path,
    source: &[u8],
    point: usize,
    permit: &WorkerPermit,
) -> Result<Option<String>, String> {
    permit.check()?;
    let Some(server) = mode.language_server() else {
        return Ok(None);
    };
    let Ok(text) = std::str::from_utf8(source) else {
        return Ok(None);
    };
    if !text.is_char_boundary(point) {
        return Ok(None);
    }
    let Some(session) = session(server, root, permit)? else {
        permit.check()?;
        return Ok(None);
    };
    let answer = session.hover(server, origin, text, point, permit);
    permit.check()?;
    Ok(answer)
}

/// Tells every live server to close the documents it holds open that are
/// not among `kept`, the files still loaded in some buffer, so that a killed
/// or evicted buffer does not leave its file open in the server for the rest
/// of the session.
///
/// Called on the UI thread, so it never waits: with no connected server (or
/// the session table busy) it returns at once, and otherwise the closing,
/// which takes each session's writer lock and may block on a stalled server,
/// runs on a detached worker. A later buffer switch catches up on a skipped
/// call.
pub(crate) fn close_documents_except(kept: Vec<PathBuf>) {
    let live: Vec<Arc<Session>> = match SESSIONS.try_lock() {
        Ok(sessions) => sessions
            .as_ref()
            .map_or_default(|sessions| sessions.values().cloned().collect()),
        Err(std::sync::TryLockError::Poisoned(error)) => error
            .into_inner()
            .as_ref()
            .map_or_default(|sessions| sessions.values().cloned().collect()),
        Err(std::sync::TryLockError::WouldBlock) => return,
    };
    if live.is_empty() {
        return;
    }
    crate::worker::spawn_named("pere-lsp-close", move || {
        let kept: HashSet<String> = kept.iter().map(|path| file_uri(path)).collect();
        for session in live.iter().filter(|session| session.alive()) {
            session.close_except(&kept);
        }
    });
}

/// Live connections by project root and language.
type Sessions = HashMap<(PathBuf, &'static str), Arc<Session>>;

static SESSIONS: Mutex<Option<Sessions>> = Mutex::new(None);

/// When each root was last found to have no warm server.
static NOT_SERVING: Mutex<Option<HashMap<(PathBuf, &'static str), Instant>>> = Mutex::new(None);

fn live_session(key: &(PathBuf, &'static str)) -> Option<Arc<Session>> {
    let mut sessions = SESSIONS.lock().unwrap_or_else(PoisonError::into_inner);
    let sessions = sessions.get_or_insert_with(HashMap::new);
    match sessions.get(key) {
        Some(session) if session.alive() => Some(Arc::clone(session)),
        Some(_) => {
            sessions.remove(key);
            None
        }
        None => None,
    }
}

/// The live connection for `root`, made if a server is warm for it.
fn session(
    server: &'static LanguageServer,
    root: &Path,
    permit: &WorkerPermit,
) -> Result<Option<Arc<Session>>, String> {
    let key = (root.to_owned(), server.language_id);
    if let Some(session) = live_session(&key) {
        return Ok(Some(session));
    }
    // Cold starts are rare and run only on workers. Keep this lock through
    // publication so two requests cannot initialize separate clients for the
    // same root. Warm clients still use the fast lookup above.
    let mut idle = NOT_SERVING.lock().unwrap_or_else(PoisonError::into_inner);
    permit.check()?;
    if let Some(session) = live_session(&key) {
        return Ok(Some(session));
    }
    let idle = idle.get_or_insert_with(HashMap::new);
    if idle
        .get(&key)
        .is_some_and(|checked| checked.elapsed() < NOT_SERVING_RETRY)
    {
        return Ok(None);
    }
    if !server.launcher.serving(root, permit)? {
        if permit.check().is_ok() {
            idle.insert(key, Instant::now());
        }
        return Ok(None);
    }
    permit.check()?;
    idle.remove(&key);
    let Ok((child, stdin, stdout)) = ServiceChild::spawn(&mut server.launcher.command()) else {
        return Ok(None);
    };
    let Some(session) = Session::start(Some(child), stdin, stdout, root, permit) else {
        return Ok(None);
    };
    permit.check()?;
    SESSIONS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get_or_insert_with(HashMap::new)
        .insert(key, Arc::clone(&session));
    Ok(Some(session))
}

/// Which unit a server counts columns in.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Encoding {
    Utf8,
    Utf16,
}

/// One connection to a language server.
struct Session {
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    pending: Arc<Mutex<HashMap<u64, mpsc::Sender<Value>>>>,
    alive: Arc<AtomicBool>,
    next_id: AtomicU64,
    encoding: Encoding,
    /// Open documents by URI: their version and a hash of the text sent.
    opened: Mutex<HashMap<String, (i64, u64)>>,
    /// Kept for its drop, which kills the client.
    _child: Option<ServiceChild>,
}

impl Session {
    /// Connects over `reader` and `writer` and initializes the server for
    /// `root`; `None` if it does not answer in time.
    fn start(
        child: Option<ServiceChild>,
        writer: impl Write + Send + 'static,
        reader: impl Read + Send + 'static,
        root: &Path,
        permit: &WorkerPermit,
    ) -> Option<Arc<Self>> {
        let writer: Arc<Mutex<Box<dyn Write + Send>>> = Arc::new(Mutex::new(Box::new(writer)));
        let pending: Arc<Mutex<HashMap<u64, mpsc::Sender<Value>>>> = Arc::default();
        let alive = Arc::new(AtomicBool::new(true));
        {
            let writer = Arc::clone(&writer);
            let pending = Arc::clone(&pending);
            let alive = Arc::clone(&alive);
            // The reader lives as long as the connection, so it keeps a
            // thread of its own rather than holding a pool thread.
            crate::worker::spawn_dedicated("pere-lsp-reader", move || {
                read_messages(BufReader::new(reader), &writer, &pending);
                alive.store(false, Ordering::Relaxed);
                // Waiting requests see their channel close.
                pending
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clear();
            });
        }
        let mut session = Self {
            writer,
            pending,
            alive,
            next_id: AtomicU64::new(1),
            encoding: Encoding::Utf16,
            opened: Mutex::default(),
            _child: child,
        };
        let uri = file_uri(root);
        let reply = session.request(
            "initialize",
            json!({
                "processId": std::process::id(),
                "rootUri": uri,
                "workspaceFolders": [{"uri": uri, "name": root.file_name().map_or_default(|name| name.to_string_lossy())}],
                "capabilities": {
                    "general": {"positionEncodings": ["utf-8", "utf-16"]},
                    "textDocument": {"definition": {"linkSupport": true}},
                },
            }),
            INITIALIZE_BUDGET,
            permit,
        )?;
        if reply.pointer("/result/capabilities/positionEncoding") == Some(&json!("utf-8")) {
            session.encoding = Encoding::Utf8;
        }
        session.notify("initialized", json!({}));
        Some(Arc::new(session))
    }

    fn alive(&self) -> bool {
        self.alive.load(Ordering::Relaxed)
    }

    fn send(&self, message: &Value) -> bool {
        let mut writer = self.writer.lock().unwrap_or_else(PoisonError::into_inner);
        write_message(&mut **writer, message).is_ok()
    }

    fn notify(&self, method: &str, params: Value) {
        self.send(&json!({"jsonrpc": "2.0", "method": method, "params": params}));
    }

    /// The server's reply to a request, or `None` when it does not come
    /// within `budget`, the job is cancelled or the connection ends.
    fn request(
        &self,
        method: &str,
        params: Value,
        budget: Duration,
        permit: &WorkerPermit,
    ) -> Option<Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (sender, receiver) = mpsc::channel();
        self.pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(id, sender);
        let sent =
            self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        let due = Instant::now() + budget;
        let reply = sent
            .then(|| {
                loop {
                    if permit.cancelled() {
                        break None;
                    }
                    let left = due.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        break None;
                    }
                    match receiver.recv_timeout(left.min(POLL)) {
                        Ok(reply) => break Some(reply),
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        Err(mpsc::RecvTimeoutError::Disconnected) => break None,
                    }
                }
            })
            .flatten();
        if reply.is_none() {
            self.pending
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&id);
            if sent && self.alive() {
                self.notify("$/cancelRequest", json!({"id": id}));
            }
        }
        reply
    }

    /// Opens `path` with `text` in the server, or sends the new text if it
    /// changed since it was last sent.
    fn sync(&self, server: &LanguageServer, path: &Path, text: &str) -> (String, i64) {
        let uri = file_uri(path);
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        text.hash(&mut hasher);
        let hash = hasher.finish();
        let mut opened = self.opened.lock().unwrap_or_else(PoisonError::into_inner);
        let version = match opened.get(&uri).copied() {
            Some((version, sent)) if sent == hash => version,
            Some((version, _)) => {
                opened.insert(uri.clone(), (version + 1, hash));
                self.notify(
                    "textDocument/didChange",
                    json!({
                        "textDocument": {"uri": uri, "version": version + 1},
                        "contentChanges": [{"text": text}],
                    }),
                );
                version + 1
            }
            None => {
                opened.insert(uri.clone(), (1, hash));
                self.notify(
                    "textDocument/didOpen",
                    json!({"textDocument": {
                        "uri": uri,
                        "languageId": server.language_id,
                        "version": 1,
                        "text": text,
                    }}),
                );
                1
            }
        };
        (uri, version)
    }

    /// Sends `textDocument/didClose` for each open document whose URI is not
    /// in `kept`, and forgets it, so a later sync opens it afresh.
    fn close_except(&self, kept: &HashSet<String>) {
        let mut opened = self.opened.lock().unwrap_or_else(PoisonError::into_inner);
        let closing: Vec<String> = opened
            .keys()
            .filter(|uri| !kept.contains(*uri))
            .cloned()
            .collect();
        for uri in closing {
            opened.remove(&uri);
            self.notify(
                "textDocument/didClose",
                json!({"textDocument": {"uri": uri}}),
            );
        }
    }

    /// The (path, 1-based line, start column in the server's unit) of each
    /// definition or reference, as `search` asks, of the name at byte
    /// `point` of `text`, the buffer of `path`.
    fn locate(
        &self,
        search: Search,
        server: &LanguageServer,
        path: &Path,
        text: &str,
        point: usize,
        permit: &WorkerPermit,
    ) -> Option<Vec<(PathBuf, usize, usize)>> {
        let (uri, _) = self.sync(server, path, text);
        let (line, character) = position(text, point, self.encoding)?;
        let mut params = json!({
            "textDocument": {"uri": uri},
            "position": {"line": line, "character": character},
        });
        let method = match search {
            Search::Definitions => "textDocument/definition",
            Search::References => {
                params["context"] = json!({"includeDeclaration": true});
                "textDocument/references"
            }
        };
        let reply = self.request(method, params, DEFINITION_BUDGET, permit)?;
        Some(definition_targets(reply.get("result")?))
    }

    fn hover(
        &self,
        server: &LanguageServer,
        path: &Path,
        text: &str,
        point: usize,
        permit: &WorkerPermit,
    ) -> Option<String> {
        let (uri, version) = self.sync(server, path, text);
        let (line, character) = position(text, point, self.encoding)?;
        let reply = self.request(
            "textDocument/hover",
            json!({
                "textDocument": {"uri": uri},
                "position": {"line": line, "character": character},
            }),
            HOVER_BUDGET,
            permit,
        )?;
        // Another request can sync the same URI while this one is in flight.
        // A hover has no document-version field, so never publish a reply
        // after our sent version was superseded, even if bytes later match.
        if self
            .opened
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&uri)
            .is_none_or(|(current, _)| *current != version)
        {
            return None;
        }
        compact_hover(reply.get("result")?)
    }
}

/// LSP Hover contents may be markup, marked strings or a list of either.
/// Prefer the first code signature; prose and full documentation stay out of
/// the single-row echo. All scanning and output are bounded on the worker.
fn compact_hover(result: &Value) -> Option<String> {
    let contents = result.get("contents").unwrap_or(result);
    let items = contents
        .as_array()
        .map_or(std::slice::from_ref(contents), Vec::as_slice);
    for item in items.iter().take(8) {
        let text = item
            .as_str()
            .or_else(|| item.get("value").and_then(Value::as_str));
        if let Some(text) = text {
            if let Some(line) = hover_line(text, true) {
                return Some(line);
            }
            if item.get("language").is_some()
                && let Some(line) = hover_line(text, false)
            {
                return Some(line);
            }
        }
    }
    for item in items.iter().take(8) {
        if item.is_string() || item.get("kind").and_then(Value::as_str) == Some("plaintext") {
            let text = item
                .as_str()
                .or_else(|| item.get("value").and_then(Value::as_str));
            if let Some(line) = text.and_then(|text| hover_line(text, false)) {
                return Some(line);
            }
        }
    }
    None
}

fn hover_line(text: &str, code_only: bool) -> Option<String> {
    let mut end = text.len().min(HOVER_SOURCE_LIMIT);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let mut fenced = false;
    for line in text[..end].lines().take(64) {
        let line = line.trim();
        if line.starts_with("```") {
            fenced = !fenced;
            continue;
        }
        if code_only != fenced
            || line.is_empty()
            || line.starts_with("//")
            || line.starts_with("/*")
            || line.starts_with("---")
            || line.starts_with("# ")
            || line.starts_with('>')
        {
            continue;
        }
        let clean = pere_text::sanitize_label(line);
        let mut chars = clean.chars();
        let mut line: String = chars.by_ref().take(HOVER_LABEL_LIMIT).collect();
        if chars.next().is_some() {
            line.pop();
            line.push('…');
        }
        if !line.is_empty() {
            return Some(line);
        }
    }
    None
}

/// Reads messages until the stream ends: responses go to their waiting
/// request, server requests get an empty answer, notifications are dropped.
fn read_messages(
    mut reader: impl BufRead,
    writer: &Mutex<Box<dyn Write + Send>>,
    pending: &Mutex<HashMap<u64, mpsc::Sender<Value>>>,
) {
    while let Ok(Some(message)) = read_message(&mut reader) {
        let id = message.get("id").cloned();
        match (message.get("method"), id) {
            (None, Some(id)) => {
                let waiting = id.as_u64().and_then(|id| {
                    pending
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .remove(&id)
                });
                if let Some(waiting) = waiting {
                    let _ = waiting.send(message);
                }
            }
            (Some(method), Some(id)) => {
                // A configuration request expects one entry per item.
                let result = if method == "workspace/configuration" {
                    let items = message
                        .pointer("/params/items")
                        .and_then(Value::as_array)
                        .map_or_default(Vec::len);
                    Value::Array(vec![Value::Null; items])
                } else {
                    Value::Null
                };
                let mut writer = writer.lock().unwrap_or_else(PoisonError::into_inner);
                let reply = json!({"jsonrpc": "2.0", "id": id, "result": result});
                if write_message(&mut **writer, &reply).is_err() {
                    return;
                }
            }
            _ => {}
        }
    }
}

fn write_message(writer: &mut dyn Write, message: &Value) -> io::Result<()> {
    let body = message.to_string();
    write!(writer, "Content-Length: {}\r\n\r\n{body}", body.len())?;
    writer.flush()
}

/// The next message, `None` at the end of the stream.
fn read_message(reader: &mut impl BufRead) -> io::Result<Option<Value>> {
    let mut length = None;
    let mut header = String::new();
    loop {
        header.clear();
        if reader.read_line(&mut header)? == 0 {
            return Ok(None);
        }
        let line = header.trim_end();
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            length = value.trim().parse::<usize>().ok();
        }
    }
    let length = length.ok_or_else(|| io::Error::other("message without Content-Length"))?;
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;
    serde_json::from_slice(&body)
        .map(Some)
        .map_err(io::Error::other)
}

/// The LSP position of byte `point` of `text`: a 0-based line and a column
/// in the server's unit.
fn position(text: &str, point: usize, encoding: Encoding) -> Option<(usize, usize)> {
    let before = text.get(..point)?;
    let line_start = before.rfind('\n').map_or_default(|at| at + 1);
    let line = before.matches('\n').count();
    let prefix = &before[line_start..];
    let character = match encoding {
        Encoding::Utf8 => prefix.len(),
        Encoding::Utf16 => prefix.encode_utf16().count(),
    };
    Some((line, character))
}

/// The (path, 1-based line, start column in the server's unit) of each
/// target in a definition result: a `Location`, an array of them, or an
/// array of `LocationLink`s, whose selection range is the name.
fn definition_targets(result: &Value) -> Vec<(PathBuf, usize, usize)> {
    let one = |item: &Value| {
        let (uri, range) = match item.get("targetUri") {
            Some(uri) => (uri, item.get("targetSelectionRange")?),
            None => (item.get("uri")?, item.get("range")?),
        };
        let path = uri_path(uri.as_str()?)?;
        let line = range.pointer("/start/line")?.as_u64()? as usize;
        let character = range.pointer("/start/character")?.as_u64()? as usize;
        Some((path, line + 1, character))
    };
    match result {
        Value::Array(items) => items.iter().filter_map(one).collect(),
        Value::Object(_) => one(result).into_iter().collect(),
        _ => Vec::new(),
    }
}

/// The 1-based character column of `units` server units into `line`.
fn unit_column(line: &str, units: usize, encoding: Encoding) -> usize {
    let mut counted = 0;
    for (index, ch) in line.chars().enumerate() {
        if counted >= units {
            return index + 1;
        }
        counted += match encoding {
            Encoding::Utf8 => ch.len_utf8(),
            Encoding::Utf16 => ch.len_utf16(),
        };
    }
    line.chars().count() + 1
}

/// `path` as a `file:` URI, percent-encoding bytes outside the unreserved
/// set and `/`.
fn file_uri(path: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    let mut uri = String::from("file://");
    for &byte in path.as_os_str().as_bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~/".contains(&byte) {
            uri.push(byte as char);
        } else {
            uri.push_str(&format!("%{byte:02X}"));
        }
    }
    uri
}

/// The path of a `file:` URI.
fn uri_path(uri: &str) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    let encoded = uri.strip_prefix("file://")?.as_bytes();
    let mut bytes = Vec::with_capacity(encoded.len());
    let mut at = 0;
    while at < encoded.len() {
        if encoded[at] == b'%' {
            let hex = std::str::from_utf8(encoded.get(at + 1..at + 3)?).ok()?;
            bytes.push(u8::from_str_radix(hex, 16).ok()?);
            at += 3;
        } else {
            bytes.push(encoded[at]);
            at += 1;
        }
    }
    Some(PathBuf::from(std::ffi::OsString::from_vec(bytes)))
}

/// Line `line` (1-based) of `text`, without its line ending.
fn raw_line(text: &[u8], line: usize) -> String {
    let content = text
        .split(|byte| *byte == b'\n')
        .nth(line.saturating_sub(1))
        .unwrap_or_default();
    let content = content.strip_suffix(b"\r").unwrap_or(content);
    String::from_utf8_lossy(content).into_owned()
}

/// `line` trimmed and safe to display.
fn display_line(line: &str) -> String {
    pere_text::sanitize_label(line.trim())
        .chars()
        .take(180)
        .collect()
}

/// The bytes of the file at `path`, or `None` if it cannot be read or is
/// too large to read for snippets.
fn read_file(path: &Path) -> Option<Vec<u8>> {
    if std::fs::metadata(path).ok()?.len() > SNIPPET_FILE_LIMIT {
        return None;
    }
    std::fs::read(path).ok()
}

#[cfg(test)]
mod tests;
