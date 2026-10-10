//! `xref-lsp`: definitions from a language server that already serves the
//! project.
//!
//! A mode names its server through a [`LanguageServer`]: the LSP language
//! ID and a [`Launcher`] that starts a client process and says whether a
//! server is already warm for a project root. The backend attaches only to
//! a warm server, so `M-.` never pays for indexing a project from cold; a
//! missing, cold, slow or empty server passes to the next backend.
//!
//! One connection per project root and language lives for the session. The
//! client process is a [`ServiceChild`], killed with the session. Messages
//! use the LSP base protocol (`Content-Length` framing over standard input
//! and output) with a reader thread that routes responses to waiting
//! requests.

use super::{Answer, Location, Search, XrefBackend, XrefQuery};
use crate::mode::MajorMode;
use crate::tui::keymap::Name;
use crate::worker::{ServiceChild, WorkerPermit};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    hash::{Hash, Hasher},
    io::{self, BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::Command,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc, Arc, Mutex, PoisonError,
    },
    time::{Duration, Instant},
};

/// How long the server may take to answer `initialize`.
const INITIALIZE_BUDGET: Duration = Duration::from_secs(2);
/// How long a definition request may take. The first request after a file
/// opens can wait for the server to analyse it.
const DEFINITION_BUDGET: Duration = Duration::from_secs(3);
/// How long a launcher's readiness check may take.
const PROBE_BUDGET: Duration = Duration::from_secs(1);
/// How long a root with no warm server is not probed again.
const NOT_SERVING_RETRY: Duration = Duration::from_secs(10);
/// How often a waiting request checks for cancellation.
const POLL: Duration = Duration::from_millis(20);
/// A target file larger than this is not read for its snippet.
const SNIPPET_FILE_LIMIT: u64 = 4 << 20;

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
    /// no indexing.
    fn serving(&self, root: &Path, permit: &WorkerPermit) -> bool;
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

    fn serving(&self, root: &Path, permit: &WorkerPermit) -> bool {
        let mut status = Command::new("ra-multiplex");
        status.arg("status");
        permit
            .run(&mut status, PROBE_BUDGET)
            .ok()
            .filter(|output| output.success())
            .is_some_and(|output| {
                multiplex_paths(&String::from_utf8_lossy(&output.stdout))
                    .any(|path| Path::new(path) == root)
            })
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
    let Some(session) = session(server, &query.root, permit) else {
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

/// Live connections by project root and language.
type Sessions = HashMap<(PathBuf, &'static str), Arc<Session>>;

static SESSIONS: Mutex<Option<Sessions>> = Mutex::new(None);

/// When each root was last found to have no warm server.
static NOT_SERVING: Mutex<Option<HashMap<(PathBuf, &'static str), Instant>>> = Mutex::new(None);

/// The live connection for `root`, made if a server is warm for it.
fn session(
    server: &'static LanguageServer,
    root: &Path,
    permit: &WorkerPermit,
) -> Option<Arc<Session>> {
    let key = (root.to_owned(), server.language_id);
    {
        let mut sessions = SESSIONS.lock().unwrap_or_else(PoisonError::into_inner);
        let sessions = sessions.get_or_insert_with(HashMap::new);
        match sessions.get(&key) {
            Some(session) if session.alive() => return Some(Arc::clone(session)),
            Some(_) => {
                sessions.remove(&key);
            }
            None => {}
        }
    }
    {
        let mut idle = NOT_SERVING.lock().unwrap_or_else(PoisonError::into_inner);
        let idle = idle.get_or_insert_with(HashMap::new);
        if idle
            .get(&key)
            .is_some_and(|checked| checked.elapsed() < NOT_SERVING_RETRY)
        {
            return None;
        }
        if !server.launcher.serving(root, permit) {
            idle.insert(key, Instant::now());
            return None;
        }
        idle.remove(&key);
    }
    let (child, stdin, stdout) = ServiceChild::spawn(&mut server.launcher.command()).ok()?;
    let session = Session::start(Some(child), stdin, stdout, root, permit)?;
    SESSIONS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get_or_insert_with(HashMap::new)
        .insert(key, Arc::clone(&session));
    Some(session)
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
            crate::worker::spawn_named("ov-lsp-reader", move || {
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
                "workspaceFolders": [{"uri": uri, "name": root.file_name().map(|name| name.to_string_lossy()).unwrap_or_default()}],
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
            .then(|| loop {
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
    fn sync(&self, server: &LanguageServer, path: &Path, text: &str) -> String {
        let uri = file_uri(path);
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        text.hash(&mut hasher);
        let hash = hasher.finish();
        let mut opened = self.opened.lock().unwrap_or_else(PoisonError::into_inner);
        match opened.get(&uri).copied() {
            Some((_, sent)) if sent == hash => {}
            Some((version, _)) => {
                opened.insert(uri.clone(), (version + 1, hash));
                self.notify(
                    "textDocument/didChange",
                    json!({
                        "textDocument": {"uri": uri, "version": version + 1},
                        "contentChanges": [{"text": text}],
                    }),
                );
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
            }
        }
        uri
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
        let uri = self.sync(server, path, text);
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
                        .map_or(0, Vec::len);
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
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                length = value.trim().parse::<usize>().ok();
            }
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
    let line_start = before.rfind('\n').map_or(0, |at| at + 1);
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
    crate::input_safety::sanitize_label(line.trim())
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
mod tests {
    use super::*;
    use std::os::unix::net::UnixStream;

    #[test]
    fn multiplex_status_lists_instance_paths() {
        let status = "- Instance\n  pid: 1\n  server: \"rust-analyzer\" []\n  path: \"/home/u/src/a b\"\n  clients:\n- Instance\n  path: \"/srv/c\"\n";
        assert_eq!(
            multiplex_paths(status).collect::<Vec<_>>(),
            ["/home/u/src/a b", "/srv/c"]
        );
    }

    #[test]
    fn positions_count_the_server_unit() {
        let text = "fn a() {}\n  λx𝄞 name\n";
        let point = text.find("name").unwrap();
        assert_eq!(
            position(text, point, Encoding::Utf8),
            Some((1, 2 + 2 + 1 + 4 + 1))
        );
        // λ is one UTF-16 unit, 𝄞 two.
        assert_eq!(
            position(text, point, Encoding::Utf16),
            Some((1, 2 + 1 + 1 + 2 + 1))
        );
        assert_eq!(position(text, 0, Encoding::Utf16), Some((0, 0)));
    }

    #[test]
    fn server_columns_become_character_columns() {
        let line = "  λ𝄞 name";
        // UTF-16: two spaces, λ one unit, 𝄞 two, a space: name at unit 6.
        assert_eq!(unit_column(line, 6, Encoding::Utf16), 6);
        // UTF-8: two spaces, λ two bytes, 𝄞 four, a space: name at byte 9.
        assert_eq!(unit_column(line, 9, Encoding::Utf8), 6);
        assert_eq!(unit_column(line, 99, Encoding::Utf8), 10);
    }

    #[test]
    fn uris_round_trip_unusual_paths() {
        let path = Path::new("/tmp/a b/c%d/é.rs");
        let uri = file_uri(path);
        assert_eq!(uri, "file:///tmp/a%20b/c%25d/%C3%A9.rs");
        assert_eq!(uri_path(&uri).unwrap(), path);
    }

    #[test]
    fn definition_results_take_every_shape() {
        let location =
            json!({"uri": "file:///r/a.rs", "range": {"start": {"line": 4, "character": 0}}});
        let link = json!({
            "targetUri": "file:///r/b.rs",
            "targetRange": {"start": {"line": 1, "character": 0}},
            "targetSelectionRange": {"start": {"line": 2, "character": 3}},
        });
        assert_eq!(
            definition_targets(&location),
            [(PathBuf::from("/r/a.rs"), 5, 0)]
        );
        assert_eq!(
            definition_targets(&json!([location, link])),
            [
                (PathBuf::from("/r/a.rs"), 5, 0),
                (PathBuf::from("/r/b.rs"), 3, 3)
            ]
        );
        assert!(definition_targets(&Value::Null).is_empty());
    }

    /// A fake server on the other end of a socket: it answers `initialize`
    /// with `encoding`, asks for configuration once, and answers each
    /// definition request with `answer`, recording what it received.
    fn fake_server(
        stream: UnixStream,
        encoding: &'static str,
        answer: Value,
    ) -> std::thread::JoinHandle<Vec<Value>> {
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut writer = stream;
            let mut seen = Vec::new();
            while let Ok(Some(message)) = read_message(&mut reader) {
                let reply = match message.get("method").and_then(Value::as_str) {
                    Some("initialize") => {
                        Some(json!({"capabilities": {"positionEncoding": encoding}}))
                    }
                    Some("textDocument/definition" | "textDocument/references") => {
                        let ask = json!({"jsonrpc": "2.0", "id": 900, "method": "workspace/configuration", "params": {"items": [{}, {}]}});
                        write_message(&mut writer, &ask).unwrap();
                        Some(answer.clone())
                    }
                    _ => None,
                };
                if let (Some(result), Some(id)) = (reply, message.get("id")) {
                    if message.get("method").is_some() {
                        let reply = json!({"jsonrpc": "2.0", "id": id, "result": result});
                        write_message(&mut writer, &reply).unwrap();
                    }
                }
                let done = message.get("method").and_then(Value::as_str) == Some("exit");
                seen.push(message);
                if done {
                    break;
                }
            }
            seen
        })
    }

    #[test]
    fn a_session_initializes_syncs_and_asks_for_definitions() {
        let (ours, theirs) = UnixStream::pair().unwrap();
        let answer = json!([{"uri": "file:///r/src/lib.rs", "range": {"start": {"line": 9, "character": 4}}}]);
        let server = fake_server(theirs, "utf-8", answer);
        let permit = WorkerPermit::for_test();
        let session = Session::start(
            None,
            ours.try_clone().unwrap(),
            ours.try_clone().unwrap(),
            Path::new("/r"),
            &permit,
        )
        .unwrap();
        assert_eq!(session.encoding, Encoding::Utf8);
        static RUST: LanguageServer = LanguageServer {
            language_id: "rust",
            launcher: &RaMultiplex,
        };
        let text = "fn main() {\n    helper();\n}\n";
        let point = text.find("helper").unwrap();
        let path = Path::new("/r/src/main.rs");
        for _ in 0..2 {
            let found = session
                .locate(Search::Definitions, &RUST, path, text, point, &permit)
                .unwrap();
            assert_eq!(found, [(PathBuf::from("/r/src/lib.rs"), 10, 4)]);
        }
        let found = session
            .locate(Search::References, &RUST, path, text, point, &permit)
            .unwrap();
        assert_eq!(found, [(PathBuf::from("/r/src/lib.rs"), 10, 4)]);
        let changed = "fn main() {\n    helper(); \n}\n";
        session.locate(Search::Definitions, &RUST, path, changed, point, &permit);
        session.notify("exit", json!({}));
        ours.shutdown(std::net::Shutdown::Write).unwrap();
        let seen = server.join().unwrap();
        let methods: Vec<_> = seen
            .iter()
            .map(|message| {
                message
                    .get("method")
                    .and_then(Value::as_str)
                    .unwrap_or("reply")
            })
            .collect();
        assert_eq!(
            methods,
            [
                "initialize",
                "initialized",
                "textDocument/didOpen",
                "textDocument/definition",
                "reply",
                "textDocument/definition",
                "reply",
                "textDocument/references",
                "reply",
                "textDocument/didChange",
                "textDocument/definition",
                "reply",
                "exit",
            ]
        );
        let position = seen[3].pointer("/params/position").unwrap();
        assert_eq!(position, &json!({"line": 1, "character": 4}));
        // The configuration request got one entry per item.
        assert_eq!(seen[4].get("result"), Some(&json!([null, null])));
        assert_eq!(
            seen[7].pointer("/params/context/includeDeclaration"),
            Some(&json!(true))
        );
        assert_eq!(
            seen[9].pointer("/params/textDocument/version"),
            Some(&json!(2))
        );
    }

    #[test]
    fn a_closed_server_gives_no_session_without_waiting() {
        let (ours, theirs) = UnixStream::pair().unwrap();
        drop(theirs);
        let started = Instant::now();
        let session = Session::start(
            None,
            ours.try_clone().unwrap(),
            ours,
            Path::new("/r"),
            &WorkerPermit::for_test(),
        );
        assert!(session.is_none());
        assert!(started.elapsed() < INITIALIZE_BUDGET);
    }
}
