use super::*;
use std::os::unix::net::UnixStream;

struct CancelledProbe;

static PROBE_ENTERED: Mutex<Option<mpsc::Sender<()>>> = Mutex::new(None);
static PROBE_RELEASE: Mutex<Option<mpsc::Receiver<()>>> = Mutex::new(None);
static PROBE_CALLS: AtomicU64 = AtomicU64::new(0);

impl Launcher for CancelledProbe {
    fn command(&self) -> Command {
        panic!("a failed readiness probe must not launch a client")
    }

    fn serving(&self, _root: &Path, _permit: &WorkerPermit) -> Result<bool, String> {
        PROBE_CALLS.fetch_add(1, Ordering::Relaxed);
        if let Some(entered) = PROBE_ENTERED.lock().unwrap().take() {
            entered.send(()).unwrap();
            PROBE_RELEASE
                .lock()
                .unwrap()
                .take()
                .unwrap()
                .recv()
                .unwrap();
        }
        Ok(false)
    }
}

#[test]
fn cancelled_readiness_probe_does_not_cache_a_negative_result() {
    static LAUNCHER: CancelledProbe = CancelledProbe;
    static SERVER: LanguageServer = LanguageServer {
        language_id: "cancelled-probe-fixture",
        launcher: &LAUNCHER,
    };
    let root = PathBuf::from("/c556/cancelled-probe");
    let key = (root.clone(), SERVER.language_id);
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    *PROBE_ENTERED.lock().unwrap() = Some(entered_tx);
    *PROBE_RELEASE.lock().unwrap() = Some(release_rx);
    PROBE_CALLS.store(0, Ordering::Relaxed);
    let (done_tx, done_rx) = mpsc::channel();
    let job = crate::worker::WorkerJob::spawn_service("Cancelled LSP probe", move |permit| {
        done_tx
            .send(session(&SERVER, &root, permit).is_ok_and(|session| session.is_none()))
            .unwrap();
        Ok(())
    });
    entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    drop(job);
    release_tx.send(()).unwrap();
    assert!(done_rx.recv_timeout(Duration::from_secs(2)).unwrap());
    assert!(!NOT_SERVING
        .lock()
        .unwrap()
        .as_ref()
        .is_some_and(|idle| idle.contains_key(&key)));
    assert!(session(&SERVER, &key.0, &WorkerPermit::for_test())
        .unwrap()
        .is_none());
    assert_eq!(PROBE_CALLS.load(Ordering::Relaxed), 2);
    NOT_SERVING.lock().unwrap().as_mut().unwrap().remove(&key);
}

#[test]
fn probe_capture_error_is_not_cached_as_a_cold_server() {
    struct OverflowProbe;
    impl Launcher for OverflowProbe {
        fn command(&self) -> Command {
            panic!("failed probe cannot start a client")
        }
        fn serving(&self, _: &Path, permit: &WorkerPermit) -> Result<bool, String> {
            let mut command = Command::new("sh");
            command.args(["-c", "printf abcd"]);
            crate::worker::ProcessOutput::optional(permit.run(&mut command, PROBE_BUDGET, 3))
                .map(|output| output.is_some())
                .map_err(|error| error.to_string())
        }
    }
    static LAUNCHER: OverflowProbe = OverflowProbe;
    static SERVER: LanguageServer = LanguageServer {
        language_id: "capture-overflow-fixture",
        launcher: &LAUNCHER,
    };
    let root = Path::new("/capture-overflow-fixture");
    for _ in 0..2 {
        let error = session(&SERVER, root, &WorkerPermit::for_test())
            .err()
            .expect("overflow must reach the backend error owner");
        assert_eq!(error, "stdout exceeded capture limit of 3 bytes");
    }
    assert!(!NOT_SERVING
        .lock()
        .unwrap()
        .as_ref()
        .is_some_and(|idle| idle.contains_key(&(root.to_owned(), SERVER.language_id))));
}

#[test]
fn multiplex_stdout_overflow_reaches_probe_error() {
    if !crate::test_fixtures::run_isolated(
        "xref::lsp::tests::multiplex_stdout_overflow_reaches_probe_error",
        |_| {},
    ) {
        return;
    }
    use std::os::unix::fs::PermissionsExt;
    let fixture = crate::test_fixtures::FixtureDir::new(&[(
        "ra-multiplex",
        b"#!/bin/sh\nhead -c 1048577 /dev/zero\n",
    )]);
    std::fs::set_permissions(
        fixture.path().join("ra-multiplex"),
        std::fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    let mut paths = vec![fixture.path().to_owned()];
    paths.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    std::env::set_var("PATH", std::env::join_paths(paths).unwrap());
    let error = RaMultiplex
        .serving(fixture.path(), &WorkerPermit::for_test())
        .unwrap_err();
    assert_eq!(error, "stdout exceeded capture limit of 1048576 bytes");
}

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

#[test]
fn compact_hover_prefers_a_sanitized_signature_across_lsp_shapes() {
    let markdown = json!({"contents": {
        "kind": "markdown",
        "value": "Documentation first.\n\n```rust\n// implementation note\nlet index: usize\n```\n\nMore documentation."
    }});
    assert_eq!(
        compact_hover(&markdown).as_deref(),
        Some("let index: usize")
    );
    assert_eq!(
        compact_hover(
            &json!({"contents": {"kind": "markdown", "value": "Only documentation here."}})
        ),
        None,
        "prose-only Markdown does not become type information"
    );
    let marked = json!({"contents": [
        "A prose paragraph",
        {"language": "rust", "value": "fn find(needle: &str) -> Option<usize>"}
    ]});
    assert_eq!(
        compact_hover(&marked).as_deref(),
        Some("fn find(needle: &str) -> Option<usize>"),
        "a marked code value takes precedence over prose"
    );
    assert_eq!(
        compact_hover(&json!({"contents": "let n: u8\u{1b}[31m"})).as_deref(),
        Some("let n: u8?[31m")
    );
    assert_eq!(compact_hover(&json!({"contents": null})), None);
    let long = "λ".repeat(HOVER_SOURCE_LIMIT);
    let compact = compact_hover(&json!({"contents": long})).unwrap();
    assert_eq!(compact.chars().count(), HOVER_LABEL_LIMIT);
    assert!(compact.ends_with('…'));
    let exact = "λ".repeat(HOVER_LABEL_LIMIT);
    assert_eq!(compact_hover(&json!({"contents": exact})), Some(exact));
}

/// A fake server on the other end of a socket: it answers `initialize`
/// with `encoding`, asks for configuration once, and answers each
/// definition, reference or hover request with `answer`, recording input.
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
                Some("initialize") => Some(json!({"capabilities": {"positionEncoding": encoding}})),
                Some(
                    "textDocument/definition" | "textDocument/references" | "textDocument/hover",
                ) => {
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
    let answer =
        json!([{"uri": "file:///r/src/lib.rs", "range": {"start": {"line": 9, "character": 4}}}]);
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
fn closing_unloaded_documents_sends_did_close_and_reopens_on_next_use() {
    let (ours, theirs) = UnixStream::pair().unwrap();
    let server = fake_server(theirs, "utf-8", json!([]));
    let permit = WorkerPermit::for_test();
    let session = Session::start(
        None,
        ours.try_clone().unwrap(),
        ours.try_clone().unwrap(),
        Path::new("/r"),
        &permit,
    )
    .unwrap();
    static RUST: LanguageServer = LanguageServer {
        language_id: "rust",
        launcher: &RaMultiplex,
    };
    let (a, b) = (Path::new("/r/src/a.rs"), Path::new("/r/src/b.rs"));
    session.locate(Search::Definitions, &RUST, a, "fn a() {}\n", 3, &permit);
    session.locate(Search::Definitions, &RUST, b, "fn b() {}\n", 3, &permit);
    // Only `b` is still loaded: `a` is closed, `b` stays open.
    session.close_except(&HashSet::from([file_uri(b)]));
    assert_eq!(
        session.opened.lock().unwrap().keys().collect::<Vec<_>>(),
        [&file_uri(b)]
    );
    // Nothing left to close sends nothing more.
    session.close_except(&HashSet::from([file_uri(b)]));
    session.locate(Search::Definitions, &RUST, a, "fn a() {}\n", 3, &permit);
    session.notify("exit", json!({}));
    ours.shutdown(std::net::Shutdown::Write).unwrap();
    let seen = server.join().unwrap();
    let notices: Vec<_> = seen
        .iter()
        .filter_map(|message| {
            let method = message.get("method").and_then(Value::as_str)?;
            method.contains("textDocument/did").then(|| {
                format!(
                    "{method} {}",
                    message.pointer("/params/textDocument/uri").unwrap()
                )
            })
        })
        .collect();
    assert_eq!(
        notices,
        [
            "textDocument/didOpen \"file:///r/src/a.rs\"",
            "textDocument/didOpen \"file:///r/src/b.rs\"",
            "textDocument/didClose \"file:///r/src/a.rs\"",
            "textDocument/didOpen \"file:///r/src/a.rs\"",
        ]
    );
}

#[test]
fn closing_unloaded_documents_never_waits_for_a_busy_session() {
    let (ours, theirs) = UnixStream::pair().unwrap();
    let server = fake_server(theirs, "utf-8", json!([]));
    let permit = WorkerPermit::for_test();
    let session = Session::start(
        None,
        ours.try_clone().unwrap(),
        ours.try_clone().unwrap(),
        Path::new("/close-busy"),
        &permit,
    )
    .unwrap();
    static RUST: LanguageServer = LanguageServer {
        language_id: "rust",
        launcher: &RaMultiplex,
    };
    let path = Path::new("/close-busy/src/a.rs");
    session.locate(Search::Definitions, &RUST, path, "fn a() {}\n", 3, &permit);
    let key = (PathBuf::from("/close-busy"), "close-busy-test");
    SESSIONS
        .lock()
        .unwrap()
        .get_or_insert_with(HashMap::new)
        .insert(key.clone(), Arc::clone(&session));
    // Another thread holds the writer, as a worker mid-`didOpen` would.
    let held = session.writer.lock().unwrap();
    let started = Instant::now();
    close_documents_except(Vec::new());
    assert!(started.elapsed() < Duration::from_millis(500));
    drop(held);
    // The detached worker then closes the document.
    let deadline = Instant::now() + Duration::from_secs(10);
    while !session.opened.lock().unwrap().is_empty() {
        assert!(Instant::now() < deadline, "the document was never closed");
        std::thread::sleep(Duration::from_millis(5));
    }
    SESSIONS.lock().unwrap().as_mut().unwrap().remove(&key);
    session.notify("exit", json!({}));
    ours.shutdown(std::net::Shutdown::Write).unwrap();
    let seen = server.join().unwrap();
    assert!(seen.iter().any(|message| {
        message.get("method").and_then(Value::as_str) == Some("textDocument/didClose")
    }));
}

#[test]
fn a_hover_uses_the_same_session_document_and_utf16_position() {
    let (ours, theirs) = UnixStream::pair().unwrap();
    let server = fake_server(
        theirs,
        "utf-16",
        json!({"contents": {"kind": "markdown", "value": "```rust\nlet index: usize\n```\nLonger docs"}}),
    );
    let permit = WorkerPermit::for_test();
    let session = Session::start(
        None,
        ours.try_clone().unwrap(),
        ours.try_clone().unwrap(),
        Path::new("/r"),
        &permit,
    )
    .unwrap();
    static RUST: LanguageServer = LanguageServer {
        language_id: "rust",
        launcher: &RaMultiplex,
    };
    let path = Path::new("/r/src/main.rs");
    let text = "fn main() {\n    let λ𝄞 index: usize = 2;\n}\n";
    let point = text.find("index").unwrap();
    assert_eq!(
        session.hover(&RUST, path, text, point, &permit).as_deref(),
        Some("let index: usize")
    );
    assert_eq!(
        session.hover(&RUST, path, text, point, &permit).as_deref(),
        Some("let index: usize")
    );
    session.notify("exit", json!({}));
    ours.shutdown(std::net::Shutdown::Write).unwrap();
    let seen = server.join().unwrap();
    let methods: Vec<_> = seen
        .iter()
        .filter_map(|message| message.get("method").and_then(Value::as_str))
        .collect();
    assert_eq!(
        methods,
        [
            "initialize",
            "initialized",
            "textDocument/didOpen",
            "textDocument/hover",
            "textDocument/hover",
            "exit",
        ]
    );
    assert_eq!(
        seen[3].pointer("/params/position"),
        Some(&json!({"line": 1, "character": 12}))
    );
}

#[test]
fn a_hover_reply_for_a_superseded_document_version_is_discarded() {
    let (ours, theirs) = UnixStream::pair().unwrap();
    let (hover_sent, hover_seen) = mpsc::channel();
    let server = std::thread::spawn(move || {
        let mut reader = BufReader::new(theirs.try_clone().unwrap());
        let mut writer = theirs;
        let mut delayed = None;
        let mut delayed_once = false;
        let mut changes = 0;
        while let Ok(Some(message)) = read_message(&mut reader) {
            let method = message.get("method").and_then(Value::as_str);
            let reply = match method {
                Some("initialize") => Some(json!({"capabilities": {}})),
                Some("textDocument/hover") if !delayed_once => {
                    delayed = message.get("id").cloned();
                    delayed_once = true;
                    hover_sent.send(()).unwrap();
                    None
                }
                Some("textDocument/hover") => Some(json!({"contents": "let index: usize"})),
                _ => None,
            };
            if method == Some("textDocument/didChange") {
                changes += 1;
                if changes == 2 {
                    let id = delayed.take().expect("the first hover is pending");
                    write_message(
                        &mut writer,
                        &json!({"jsonrpc": "2.0", "id": id,
                            "result": {"contents": "let stale: usize"}}),
                    )
                    .unwrap();
                }
            }
            if let (Some(result), Some(id)) = (reply, message.get("id")) {
                write_message(
                    &mut writer,
                    &json!({"jsonrpc": "2.0", "id": id, "result": result}),
                )
                .unwrap();
            }
            if method == Some("exit") {
                break;
            }
        }
    });
    let permit = WorkerPermit::for_test();
    let session = Session::start(
        None,
        ours.try_clone().unwrap(),
        ours.try_clone().unwrap(),
        Path::new("/r"),
        &permit,
    )
    .unwrap();
    static RUST: LanguageServer = LanguageServer {
        language_id: "rust",
        launcher: &RaMultiplex,
    };
    let path = Path::new("/r/src/main.rs");
    let first = "let index: usize = 1;\n";
    let changed = "let index: usize = 2;\n";
    let waiting = Arc::clone(&session);
    let hover =
        std::thread::spawn(move || waiting.hover(&RUST, path, first, 4, &WorkerPermit::for_test()));
    hover_seen.recv_timeout(Duration::from_secs(2)).unwrap();
    let (uri, changed_version) = session.sync(&RUST, path, changed);
    assert_eq!(changed_version, 2);
    let (restored_uri, restored_version) = session.sync(&RUST, path, first);
    assert_eq!(restored_uri, uri);
    assert_eq!(
        restored_version, 3,
        "restoring bytes still advances the version"
    );
    assert!(session
        .opened
        .lock()
        .unwrap()
        .get(&uri)
        .is_some_and(|(version, _)| *version == restored_version));
    assert_eq!(hover.join().unwrap(), None);
    assert_eq!(
        session.hover(&RUST, path, first, 4, &permit).as_deref(),
        Some("let index: usize"),
        "the current version still publishes a hover"
    );
    session.notify("exit", json!({}));
    ours.shutdown(std::net::Shutdown::Write).unwrap();
    server.join().unwrap();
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
