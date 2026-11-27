//! Deferred startup admission is a one-shot token, not a runtime owner.

use super::{DeferredExtras, Startup, initialize, supports_scroll_regions};
use crate::document::OutlineDocument;
use crate::document::mode::ORG_MODE;
use crate::navigation_target::{InitialTarget, JumpTarget};
use crate::test_fixtures::{FixtureDir, REGION_CARD, run_isolated};
use crate::tui::presenter::UiOutput;
use crate::tui::tests::support::TestOutput;
use std::path::PathBuf;
use std::{cell::RefCell, rc::Rc};

#[cfg(not(target_os = "wasi"))]
const PREPARATION_STAGES: &[&str] = &[
    "initial resource load",
    "initial document preparation",
    "document projection",
    "document projection validation",
    "document structure",
    "markdown parse and projection",
    "markdown code-span resolution",
    "document view construction and styling",
];

#[cfg(not(target_os = "wasi"))]
fn exercise_document_startup(path: &std::path::Path, text: &str) {
    let resource = crate::resource::ResourceData::from_file(text.as_bytes().to_vec(), None, path);
    let prepared = crate::document::OutlineDocument::prepare_resource_with_structure(
        crate::mode::mode_for(path),
        resource,
        path,
        crate::document::Escapes::Dropped,
        true,
        &crate::test_fixtures::catalog(),
    )
    .unwrap();
    let _view = super::super::App::from_document_with_runtime(
        &prepared.document,
        path,
        100,
        30,
        prepared.runtime,
    );
}

#[cfg(not(target_os = "wasi"))]
#[test]
fn ordinary_file_startup_defers_the_recorder_and_adds_no_stages() {
    const TEST: &str =
        "tui::bootstrap::tests::ordinary_file_startup_defers_the_recorder_and_adds_no_stages";
    let root = tempfile::tempdir().unwrap();
    if !crate::test_fixtures::run_isolated(TEST, |command| {
        command
            .env("HOME", root.path())
            .env("XDG_CONFIG_HOME", root.path())
            .env("XDG_STATE_HOME", root.path())
            .env_remove("PERE_WORKER_AFFINITY");
    }) {
        return;
    }
    assert!(
        super::EarlyStartup::start_if_requested(false, None, false, crate::BuildIdentity::DEV)
            .unwrap()
            .is_none()
    );
    assert!(!crate::event_trace::enabled());
    let resource = crate::worker::WorkerJob::spawn("Initial resource", |_| {
        assert!(!crate::event_trace::enabled());
        assert!(crate::event_trace::startup_stage("initial resource load").is_none());
        Ok(())
    });
    resource.wait_result().unwrap();
    for (path, text) in [
        ("/test.org", "* Heading\nBody\n"),
        ("/test.md", "# Heading\n`file`\n"),
    ] {
        let job = crate::worker::WorkerJob::spawn("Initial document", move |_| {
            assert!(!crate::event_trace::enabled());
            exercise_document_startup(std::path::Path::new(path), text);
            Ok(())
        });
        job.wait_result().unwrap();
    }
    let telemetry = super::Telemetry::start(Some(false), crate::BuildIdentity::DEV).unwrap();
    assert!(crate::event_trace::enabled());
    let _context = crate::event_trace::context_guard(crate::event_trace::Context::root(
        crate::event_trace::new_event_id(),
    ));
    assert!(crate::event_trace::startup_stage("initial resource load").is_none());
    assert!(super::super::document_preparation_stage(false).is_none());
    exercise_document_startup(std::path::Path::new("/test.md"), "# Heading\n`file`\n");
    assert!(crate::event_trace::startup_stage("document view construction and styling").is_none());
    drop(telemetry);
}

#[cfg(not(target_os = "wasi"))]
#[test]
fn ordinary_recorder_omits_document_preparation_stages() {
    const TEST: &str = "tui::bootstrap::tests::ordinary_recorder_omits_document_preparation_stages";
    if !crate::test_fixtures::run_isolated(TEST, |_| {}) {
        return;
    }
    let mut reader = crate::event_trace::start_session(256, 64, std::time::Instant::now()).unwrap();
    let _context = crate::event_trace::context_guard(crate::event_trace::Context::root(
        crate::event_trace::new_event_id(),
    ));
    for (path, text) in [
        ("/test.org", "* Heading\nBody\n"),
        ("/test.md", "# Heading\n`file`\n"),
    ] {
        exercise_document_startup(std::path::Path::new(path), text);
    }
    crate::event_trace::flush();
    while let Ok(batch) = reader.try_recv() {
        for record in batch.records[..batch.len].iter().flatten() {
            if let crate::event_trace::Record::Attribute {
                key: "pere.stage.name",
                value: crate::event_trace::AttributeValue::Text(name),
                ..
            } = record
            {
                assert!(
                    !PREPARATION_STAGES.contains(name),
                    "unexpected stage {name}"
                );
            }
        }
    }
}

#[cfg(not(target_os = "wasi"))]
#[test]
fn instrumented_document_startup_records_each_preparation_stage() {
    const TEST: &str =
        "tui::bootstrap::tests::instrumented_document_startup_records_each_preparation_stage";
    if !crate::test_fixtures::run_isolated(TEST, |_| {}) {
        return;
    }
    let mut reader = crate::event_trace::start_session(256, 64, std::time::Instant::now()).unwrap();
    reader.enable_startup_diagnostics();
    let _context = crate::event_trace::context_guard(crate::event_trace::Context::root(
        crate::event_trace::new_event_id(),
    ));
    drop(crate::event_trace::startup_stage("initial resource load"));
    for (path, text) in [
        ("/test.org", "* Heading\nBody\n"),
        ("/test.md", "# Heading\n`file`\n"),
    ] {
        let job = crate::worker::WorkerJob::spawn("Initial document", move |_| {
            let stage = super::super::document_preparation_stage(true);
            exercise_document_startup(std::path::Path::new(path), text);
            drop(stage);
            crate::event_trace::flush();
            Ok(())
        });
        job.wait_result().unwrap();
    }
    crate::event_trace::flush();
    let mut names = std::collections::HashSet::new();
    while let Ok(batch) = reader.try_recv() {
        for record in batch.records[..batch.len].iter().flatten() {
            if let crate::event_trace::Record::Attribute {
                key: "pere.stage.name",
                value: crate::event_trace::AttributeValue::Text(name),
                ..
            } = record
            {
                names.insert(*name);
            }
        }
    }
    for expected in PREPARATION_STAGES {
        assert!(names.contains(expected), "missing stage {expected}");
    }
    #[cfg(target_os = "linux")]
    assert!(names.contains("startup worker thread identity"));
}

#[cfg(not(target_os = "wasi"))]
#[test]
fn early_file_startup_carries_one_request_into_initial_workers() {
    let root = tempfile::tempdir().unwrap();
    if !crate::test_fixtures::run_isolated(
        "tui::bootstrap::tests::early_file_startup_carries_one_request_into_initial_workers",
        |command| {
            command
                .env("HOME", root.path())
                .env("XDG_CONFIG_HOME", root.path())
                .env("XDG_STATE_HOME", root.path())
                .env_remove("PERE_WORKER_AFFINITY");
        },
    ) {
        return;
    }
    let early =
        super::EarlyStartup::start_if_requested(true, None, false, crate::BuildIdentity::DEV)
            .unwrap()
            .unwrap();
    let expected = early.request.context;
    for label in ["Initial resource", "Initial document"] {
        let job = {
            let _context = early.enter();
            crate::worker::WorkerJob::spawn(label, move |_| {
                let current = crate::event_trace::current().unwrap();
                let stage = if label == "Initial document" {
                    super::super::document_preparation_stage(false)
                } else {
                    crate::event_trace::stage("startup handoff test")
                };
                Ok((current, stage.is_some()))
            })
        };
        let (observed, recorded) = job.wait_result().unwrap();
        assert_eq!(observed.event_id, expected.event_id);
        assert_eq!(observed.trace_id, expected.trace_id);
        assert_ne!(observed.span_id, expected.span_id);
        assert!(recorded);
    }
    assert!(crate::event_trace::current().is_none());
}

/// No result receiver can be made from a bare channel. Publication methods
/// belong to UiSender; remaining send/try_send calls are worker requests only.
fn ui_channel_violations(path: &str, source: &str) -> Vec<String> {
    fn visit(
        node: tree_sitter::Node<'_>,
        source: &str,
        function: &str,
        calls: &mut Vec<(String, String)>,
    ) {
        let text = |node: tree_sitter::Node<'_>| -> String {
            node.utf8_text(source.as_bytes())
                .unwrap()
                .chars()
                .filter(|c| !c.is_whitespace())
                .collect()
        };
        let function = if node.kind() == "function_item" {
            text(node.child_by_field_name("name").unwrap())
        } else {
            function.to_owned()
        };
        if node.kind() == "use_declaration" {
            let imported = text(node);
            if imported.contains("mpsc")
                && (imported.contains("channel") || imported.contains("mpscas"))
            {
                calls.push((function.clone(), format!("import:{imported}")));
            }
        }
        if node.kind() == "call_expression" {
            let callee = node.child_by_field_name("function").unwrap();
            let name = text(callee);
            let constructor = name.split("::<").next().unwrap();
            if constructor.ends_with("::channel")
                || constructor.ends_with("::sync_channel")
                || name == "sync_channel"
                || (name == "channel"
                    && source.lines().any(|line| {
                        line.contains("use ") && line.contains("mpsc") && line.contains("channel")
                    }))
            {
                calls.push((function.clone(), "channel".into()));
            }
            if name.ends_with("::send") || name.ends_with("::try_send") {
                calls.push((function.clone(), "qualified raw send".into()));
            }
            if callee.kind() == "field_expression" {
                let method = text(callee.child_by_field_name("field").unwrap());
                if matches!(method.as_str(), "send" | "try_send") {
                    calls.push((
                        function.clone(),
                        format!(
                            "send:{}",
                            text(callee.child_by_field_name("value").unwrap())
                        ),
                    ));
                }
            }
        }
        let mut attributes = String::new();
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            if child.kind() == "attribute_item" {
                attributes.push_str(&text(child));
                continue;
            }
            if matches!(child.kind(), "line_comment" | "block_comment") {
                continue;
            }
            let test = attributes.contains("#[test]")
                || attributes.contains("#[cfg(test)]")
                || (attributes.contains("#[cfg(all(")
                    && attributes.contains("test")
                    && !attributes.contains("any(")
                    && !attributes.contains("not(test)"));
            if !test {
                visit(child, source, &function, calls);
            }
            attributes.clear();
        }
    }
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&tree_sitter_rust::LANGUAGE.into())
        .unwrap();
    let tree = parser.parse(source, None).unwrap();
    let mut calls = Vec::new();
    visit(tree.root_node(), source, "", &mut calls);
    let mut constructors = std::collections::BTreeMap::<String, usize>::new();
    calls
        .into_iter()
        .filter_map(|(function, call)| {
            // These three channels carry requests away from UI, never results:
            // syntax WorkerInput, collector Request, and disk-log output strings.
            let allowed = match (path, function.as_str(), call.as_str()) {
                ("src/tui/source_view/service.rs", "start", "channel")
                | ("src/tui/interaction_collector.rs", "start", "channel")
                | ("src/tui/disk_log.rs", "start_with", "channel") => {
                    let count = constructors.entry(function.clone()).or_default();
                    *count += 1;
                    *count == 1
                }
                (
                    "src/tui/source_view/service.rs",
                    _,
                    "send:self.service.requests" | "send:whole.worker",
                ) => true,
                ("src/tui/source_view.rs", _, "send:self.request") => true, // SourceDemand sends WorkerInput.
                ("src/tui/interaction_collector.rs", "request", "send:service.request") => true,
                // Both calls send a dump request to the collector, not a UI result.
                ("src/tui/interaction_collector.rs", "send", "send:self.sender")
                | ("src/tui/interaction_dump.rs", "request", "send:sender") => true,
                // The acknowledgement goes from the collector to its worker;
                // the worker publishes the final UI result through WorkerJob.
                ("src/tui/interaction_dump.rs", "request", "channel")
                | ("src/tui/interaction_dump.rs", "finish", "send:self.completion") => {
                    if call == "channel" {
                        let count = constructors.entry(function.clone()).or_default();
                        *count += 1;
                        *count == 1
                    } else {
                        true
                    }
                },
                ("src/tui/disk_log.rs", "log", "send:sender") => true,
                // The disk writer's explicit request-only constructor import.
                (
                    "src/tui/disk_log.rs",
                    _,
                    "import:usestd::sync::mpsc::{Receiver,SyncSender,TrySendError,sync_channel};",
                ) => true,
                // The shared publication primitive owns the only raw UI result
                // constructors and sends; its private receiver cannot escape it.
                ("crates/pere-runtime/src/worker/ui_channel.rs", "ui_channel" | "ui_sync_channel", "channel")
                // Pipe chunks feed the subprocess worker, not the UI. Latest
                // requests feed its serial worker; results use UiReceiver.
                | ("crates/pere-runtime/src/worker.rs", "spawn_pipe_reader" | "spawn_notifying", "channel")
                // RPC replies are awaited inside WorkerPermit operations. Their
                // eventual presentation results go through WorkerJob.
                | ("src/frontend/transport.rs", "from_socket" | "request_operation", "channel")
                | ("src/xref/lsp.rs", "request", "channel") => {
                    let count = constructors.entry(function.clone()).or_default();
                    *count += 1;
                    *count == 1
                }
                ("crates/pere-runtime/src/worker/ui_channel.rs", "publish_with" | "try_publish_with", "send:sender")
                | ("crates/pere-runtime/src/worker.rs", "spawn_pipe_reader", "send:send")
                | ("crates/pere-runtime/src/worker.rs", "request", "send:self.requests") => true,
                // Trace batches go to the collector and recycled storage goes
                // back to producers. Collector presentation replies use UiReceiver.
                ("crates/pere-runtime/src/event_trace.rs", "transport_at", "channel") => {
                    let count = constructors.entry(function.clone()).or_default();
                    *count += 1;
                    *count <= 2
                }
                ("crates/pere-runtime/src/event_trace.rs", "drop", "send:self.recycle")
                | ("crates/pere-runtime/src/event_trace.rs", "transport_at", "send:recycle")
                | ("crates/pere-runtime/src/event_trace.rs", "publish_to", "send:recorder.sender") => true,
                // Socket output is sent to the controller writer; pending replies
                // only resume the worker operation, never UI collection.
                ("src/frontend/transport.rs", "send", "send:self.outgoing")
                | ("src/frontend/transport.rs", "disconnect" | "message", "send:pending")
                | ("src/xref/lsp.rs", "read_messages", "send:waiting") => true,
                // The extension compile pool's coordinator and its tasks talk
                // over two private channels (admission requests and results,
                // and each task's admission reply); all of it stays on the
                // worker job that owns the preparation, never the UI.
                ("crates/pere-ext/src/pool.rs", "run_each", "channel") => {
                    let count = constructors.entry(function.clone()).or_default();
                    *count += 1;
                    *count <= 2
                }
                ("crates/pere-ext/src/pool.rs", "run_each", "send:sender" | "send:reply") => true,
                // These are methods writing protocol messages, not channel sends.
                ("src/frontend/transport.rs", "error" | "reply" | "request_operation", "send:self")
                | ("src/xref/lsp.rs", "notify" | "request", "send:self") => true,
                _ => false,
            };
            (!allowed).then(|| format!("{path}: {function}: {call}"))
        })
        .collect()
}

#[cfg_attr(
    pere_embed_test_corpus,
    ignore = "source scans require the build checkout"
)]
#[test]
fn ui_results_cannot_bypass_publication_channels() {
    use crate::test_fixtures::{is_test_only_source, sources};
    let mut violations = Vec::new();
    for &(path, source) in sources() {
        if path == "src/tui/source_view/embedded_tests.rs" {
            let parent = sources()
                .iter()
                .find(|(path, _)| *path == "src/tui/source_view.rs")
                .unwrap()
                .1;
            assert!(parent.contains("#[cfg(test)]\nmod embedded_tests;"));
            continue;
        }
        if (path.starts_with("src/") || path.starts_with("crates/")) && !is_test_only_source(path) {
            violations.extend(ui_channel_violations(path, source));
        }
    }
    assert!(
        violations.is_empty(),
        "unnotified UI channels: {violations:#?}"
    );
}

#[test]
fn publication_guard_rejects_constructors_and_raw_sends_but_ignores_fixtures() {
    assert_eq!(
        ui_channel_violations(
            "src/tui/new.rs",
            r#"
        fn start() { let (tx, rx) = std::sync::mpsc::channel::<u8>(); tx.send(1); }
        #[cfg(test)] mod tests { fn fixture() { mpsc::channel(); tx.send(1); } }
        fn later() { tx.try_send(2); }
    "#
        )
        .len(),
        3
    );
    assert!(
        !ui_channel_violations(
            "src/tui/new.rs",
            "use std::sync::mpsc::{channel as make}; fn start() { make(); }"
        )
        .is_empty()
    );
    assert!(
        !ui_channel_violations(
            "src/tui/new.rs",
            "fn start() { std::sync::mpsc::Sender::send(&tx, 1); }"
        )
        .is_empty()
    );
    for path in ["src/render/code.rs", "crates/pere-render/src/lib.rs"] {
        assert_eq!(
            ui_channel_violations(path, "fn line() { mpsc::channel(); tx.send(rows); }").len(),
            2
        );
    }
    // The dump's exact worker channel entries do not admit a UI result send.
    for source in [
        "fn request() { let (tx, rx) = mpsc::channel(); ui_result.send(value); }",
        "fn finish() { self.completion.send(value); ui_result.send(value); }",
    ] {
        assert_eq!(
            ui_channel_violations("src/tui/interaction_dump.rs", source).len(),
            1
        );
    }
    assert_eq!(
        ui_channel_violations(
            "src/tui/interaction_collector.rs",
            "fn send() { self.sender.try_send(request); ui_result.send(value); }"
        )
        .len(),
        1
    );
    assert_eq!(
        ui_channel_violations(
            "src/tui/interaction_dump.rs",
            "fn request() { mpsc::channel(); mpsc::channel(); }"
        )
        .len(),
        1
    );
    // Adding a second channel to an allowed request constructor is forbidden.
    assert_eq!(
        ui_channel_violations(
            "src/tui/source_view/service.rs",
            "fn start() { mpsc::channel(); mpsc::channel(); }"
        )
        .len(),
        1
    );
}

#[test]
fn successful_admission_returns_extra_files_once() {
    let files = [PathBuf::from("one.org"), PathBuf::from("two.rs")];
    let mut extras = DeferredExtras::new(&files);

    assert_eq!(extras.take_ready(), Some(files.as_slice()));
    assert!(extras.take_ready().is_none());
    assert!(extras.take_ready().is_none());
}

#[test]
fn empty_extras_never_admit_a_load() {
    let mut empty = DeferredExtras::new(&[]);
    assert!(empty.take_ready().is_none());
    assert!(empty.take_ready().is_none());
}

#[test]
fn spent_admission_checks_allocate_nothing() {
    let files = [PathBuf::from("extra.org")];
    let mut spent = DeferredExtras::new(&files);
    assert_eq!(spent.take_ready(), Some(files.as_slice()));

    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..8 {
            assert!(spent.take_ready().is_none());
        }
    });
    assert_eq!(allocations, 0);
}

// A test process never saves to or reads from the user's own state and
// config directories, whatever its environment says.
#[test]
fn test_startup_keeps_only_fixture_directories() {
    use super::StartupPaths;
    let fixture = crate::test_fixtures::FixtureDir::new(&[]);
    let state = fixture.path().join("state");
    let capture = |state: Option<&std::path::Path>, faces: Option<&str>| {
        StartupPaths::capture(
            |name| match name {
                "HOME" => Some("/home/someone".into()),
                "XDG_STATE_HOME" => state.map(|dir| dir.as_os_str().to_owned()),
                "PERE_FACES" => faces.map(Into::into),
                _ => None,
            },
            Err(std::io::ErrorKind::NotFound.into()),
            None,
        )
        .without_user_directories()
    };
    let user = capture(None, None);
    assert_eq!(
        (user.state_dir, user.config_dir, user.faces_file),
        (None, None, None)
    );
    let fixture_state = capture(Some(&state), Some("/faces/custom.toml"));
    assert_eq!(fixture_state.state_dir, Some(state.join("peregrine")));
    assert_eq!(fixture_state.config_dir, None);
    // An explicit faces file is the test's own choice.
    assert_eq!(
        fixture_state.faces_file,
        Some(("/faces/custom.toml".into(), true))
    );
    let started = super::startup_paths();
    for dir in [&started.state_dir, &started.config_dir]
        .into_iter()
        .flatten()
    {
        assert!(
            dir.starts_with(std::env::temp_dir()) || dir.starts_with("/dev/null"),
            "{dir:?}"
        );
    }
}

#[test]
fn captured_settings_preserve_empty_absent_and_explicit_values() {
    use super::{Environment, StartupPaths};
    let paths = StartupPaths::capture(
        |name| match name {
            "HOME" => Some("/captured".into()),
            "XDG_CONFIG_HOME" => Some("".into()),
            "XDG_STATE_HOME" => Some("/state".into()),
            "PERE_FACES" => Some("/faces/custom.toml".into()),
            _ => None,
        },
        Err(std::io::ErrorKind::NotFound.into()),
        None,
    );
    assert_eq!(
        paths.config_dir.as_deref(),
        Some(std::path::Path::new("/captured/.config/peregrine"))
    );
    assert_eq!(
        paths.state_dir.as_deref(),
        Some(std::path::Path::new("/state/peregrine"))
    );
    assert_eq!(paths.faces_file, Some(("/faces/custom.toml".into(), true)));
    let settings = Environment::from_environment(paths, |name| match name {
        "TMUX" => Some("".into()), // Presence, even empty, keeps tmux transport.
        "TMUX_PANE" => Some("%7".into()),
        "PERE_DIRECTORY_PREFETCH" => Some("1".into()),
        "PERE_WORKER_AFFINITY" => Some("pool".into()),
        "PERE_EDITOR" => Some("my-editor --wait".into()),
        _ => None,
    });
    assert!(settings.terminal.tmux && settings.directory_prefetch && settings.pool_affinity);
    assert_eq!(
        settings.tmux_pane.as_deref(),
        Some(std::ffi::OsStr::new("%7"))
    );
    assert_eq!(settings.editor[0].as_deref(), Some("my-editor --wait"));
    assert!(settings.editor_provider(Default::default()).is_ok());
    let absent = StartupPaths::capture(|_| None, Err(std::io::ErrorKind::NotFound.into()), None);
    assert!(
        absent.config_dir.is_none() && absent.state_dir.is_none() && absent.faces_file.is_none()
    );
    let settings =
        Environment::from_environment(absent, |name| (name == "TMUX_PANE").then(|| "%8".into()));
    assert!(!settings.terminal.tmux && !settings.directory_prefetch && !settings.pool_affinity);
    assert!(settings.tmux_pane.is_none());
}

#[test]
fn startup_capture_keeps_working_directory_and_installed_readme() {
    use super::StartupPaths;
    let root = crate::test_fixtures::fixture_temp_root()
        .join(format!("pere-startup-install-{}", std::process::id()));
    let bin = root.join("bin");
    let doc = root.join("share/doc/peregrine");
    for directory in [&bin, &doc] {
        std::fs::create_dir_all(directory).unwrap();
    }
    std::fs::write(doc.join("README.md"), "installed").unwrap();
    let launch = std::path::PathBuf::from("/launch/directory");
    let paths = StartupPaths::capture(|_| None, Ok(launch.clone()), Some(&bin.join("pere")));
    assert_eq!(paths.shared.working_directory.as_ref(), Some(&launch));
    // `..` is resolved, so the link names the installed file plainly.
    assert_eq!(paths.readme, Some(doc.join("README.md")));
    std::fs::remove_dir_all(&root).unwrap();
    let unknown = StartupPaths::capture(|_| None, Err(std::io::ErrorKind::NotFound.into()), None);
    assert!(unknown.shared.working_directory.is_none());
    // The OS reason survives for errors that need the directory later.
    assert_eq!(
        unknown.shared.working_directory_error.as_deref(),
        Some(
            std::io::Error::from(std::io::ErrorKind::NotFound)
                .to_string()
                .as_str()
        )
    );
}

/// Search syntax rather than strings: comments and fixture strings do not
/// count, and cfg(test) items remain excluded even in mixed production files.
/// Process facts fixed for the session: environment variables, the working
/// directory, the executable's path and the home and temporary directories.
/// `path::absolute` reads the working directory for a relative path; use
/// `crate::paths::absolute_path`, its one exempt caller, instead.
/// The system time zone is one too: it rereads `TZ` and `/etc/localtime`.
/// Local time goes through `tui::local_time`, which uses the zone that the
/// startup capture resolved; `chrono` is gone from the dependencies.
const RUNTIME_ENVIRONMENT_CALLS: [&str; 12] = [
    "env::var",
    "env::var_os",
    "env::vars",
    "env::vars_os",
    "env::current_dir",
    "env::current_exe",
    "env::home_dir",
    "env::temp_dir",
    "path::absolute",
    "TimeZone::system",
    "TimeZone::try_system",
    "Zoned::now",
];

/// Receivers that make `canonicalize` resolve the current directory, which
/// realpath does with `getcwd`. Other relative receivers are not visible to
/// a syntax scan; they go through `crate::paths::absolute_path` by review.
const RELATIVE_CANONICALIZE_RECEIVERS: [&str; 2] = ["Path::new(\".\")", "PathBuf::from(\".\")"];

/// Existing startup-only entry points, plus the explicitly approved HOME
/// fallback for CLI startup and isolated test executables, by file and
/// function name.
const STARTUP_FUNCTIONS: [(&str, &str); 7] = [
    ("src/tui/bootstrap.rs", "capture"),
    ("src/cli.rs", "run_arguments"),
    ("src/cli.rs", "color_forced"),
    ("src/tui/interaction_timing.rs", "full_usage_requested"),
    ("crates/pere-runtime/src/worker/affinity.rs", "capture"),
    ("src/paths.rs", "home_dir"),
    // Calls std::path::absolute only on absolute paths, which never getcwd.
    ("src/paths.rs", "absolute_path"),
];

fn runtime_environment_calls(path: &str, source: &str) -> Vec<String> {
    fn visit(node: tree_sitter::Node<'_>, path: &str, source: &str, calls: &mut Vec<String>) {
        // The grammar can reject newer Rust syntax. Unknown syntax containing
        // an environment lookup fails closed rather than escaping the scan.
        if node.is_error() && {
            let text = node.utf8_text(source.as_bytes()).unwrap();
            RUNTIME_ENVIRONMENT_CALLS
                .iter()
                .any(|call| text.contains(call))
        } {
            calls.push(format!(
                "{path}:{}: unparsed environment lookup",
                node.start_position().row + 1
            ));
        }
        if node.kind() == "function_item" {
            let name = node
                .child_by_field_name("name")
                .unwrap()
                .utf8_text(source.as_bytes())
                .unwrap();
            if STARTUP_FUNCTIONS.contains(&(path, name)) {
                return;
            }
        }
        if node.kind() == "call_expression" {
            let callee = node.child_by_field_name("function").unwrap();
            if callee.kind() == "field_expression" {
                let field = callee.child_by_field_name("field").unwrap();
                let receiver: String = callee
                    .child_by_field_name("value")
                    .unwrap()
                    .utf8_text(source.as_bytes())
                    .unwrap()
                    .chars()
                    .filter(|ch| !ch.is_whitespace())
                    .collect();
                if field.utf8_text(source.as_bytes()).unwrap() == "canonicalize"
                    && RELATIVE_CANONICALIZE_RECEIVERS
                        .iter()
                        .any(|relative| receiver.contains(relative))
                {
                    calls.push(format!(
                        "{path}:{}: relative canonicalize",
                        node.start_position().row + 1
                    ));
                }
            }
        }
        if node.kind() == "identifier" && node.utf8_text(source.as_bytes()) == Ok("chrono") {
            calls.push(format!("{path}:{}: chrono", node.start_position().row + 1));
        }
        if node.kind() == "scoped_identifier" {
            let text: String = node
                .utf8_text(source.as_bytes())
                .unwrap()
                .chars()
                .filter(|ch| !ch.is_whitespace())
                .collect();
            if RUNTIME_ENVIRONMENT_CALLS
                .iter()
                .any(|suffix| text.ends_with(suffix))
            {
                calls.push(format!("{path}:{}: {text}", node.start_position().row + 1));
            }
        }
        let mut attributes = String::new();
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            if child.kind() == "attribute_item" {
                attributes.extend(
                    child
                        .utf8_text(source.as_bytes())
                        .unwrap()
                        .chars()
                        .filter(|ch| !ch.is_whitespace()),
                );
                continue;
            }
            if matches!(child.kind(), "line_comment" | "block_comment") {
                continue;
            }
            let test_only = attributes.contains("#[test]")
                || attributes.contains("#[cfg(test)]")
                || (attributes.contains("#[cfg(all(")
                    && attributes.contains("test")
                    && !attributes.contains("any(")
                    && !attributes.contains("not(test)"));
            if !test_only {
                visit(child, path, source, calls);
            }
            attributes.clear();
        }
    }
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&tree_sitter_rust::LANGUAGE.into())
        .unwrap();
    let tree = parser.parse(source, None).unwrap();
    let mut calls = Vec::new();
    visit(tree.root_node(), path, source, &mut calls);
    calls
}

#[cfg_attr(
    pere_embed_test_corpus,
    ignore = "source scans require the build checkout"
)]
#[test]
fn environment_reads_stay_at_startup_across_all_sources() {
    use crate::test_fixtures::{is_test_only_source, sources};
    const HARNESSES: &[(&str, &str, &str)] = &[
        (
            "src/directory/profile_harness.rs",
            "src/directory.rs",
            "#[cfg(test)]pub(crate)modprofile_harness;",
        ),
        (
            "src/tui/source_view/highlight/ts_colour_spike.rs",
            "src/tui/source_view/highlight.rs",
            "#[cfg(test)]modts_colour_spike;",
        ),
    ];
    for &(file, parent, declaration) in HARNESSES {
        let source = sources()
            .iter()
            .find(|(path, _)| *path == parent)
            .unwrap()
            .1;
        let code: String = source.chars().filter(|ch| !ch.is_whitespace()).collect();
        assert!(
            code.contains(declaration),
            "{file} is no longer a test-only harness"
        );
    }
    let mut violations = Vec::new();
    for &(path, source) in sources() {
        if !path.starts_with("src/")
            || is_test_only_source(path)
            || HARNESSES.iter().any(|(file, _, _)| *file == path)
        {
            continue;
        }
        // The standalone tmux picker finishes expansion before any viewer starts.
        if matches!(path, "src/tmux_pick.rs" | "src/tmux_pick/text.rs") {
            continue;
        }
        violations.extend(runtime_environment_calls(path, source));
    }
    assert!(
        violations.is_empty(),
        "runtime environment reads: {violations:#?}"
    );
}

#[test]
fn environment_guard_finds_transitive_and_post_test_module_reads() {
    let code = r#"
        fn handler() { std::env::var_os("HOME"); }
        #[cfg(test)] mod tests { fn fixture() { std::env::var("FIXTURE"); } }
        fn worker() { std::env::var("PATH"); }
        fn text() { let _ = "std::env::var_os(ignored)"; }
        fn indirect() { let read = std::env::var_os; read("HOME"); }
        #[test] fn harness() { std::env::var_os("HARNESS"); }
    "#;
    let calls = runtime_environment_calls("src/shared.rs", code);
    assert_eq!(calls.len(), 3);
    assert!(calls[0].ends_with("std::env::var_os"));
    assert!(calls[1].ends_with("std::env::var"));
}

#[test]
fn environment_guard_finds_process_path_queries() {
    let code = r#"
        fn capture() { std::env::current_dir(); std::env::current_exe(); }
        fn labels() { std::env::current_dir(); }
        fn help() { let exe = env::current_exe(); }
        fn home() { std::env::home_dir(); }
        fn temporary() { std::env::temp_dir(); }
        fn spawn(command: &mut Command) { command.current_dir("/"); }
        fn store(path: &Path) { std::path::absolute(path); }
        fn here() { Path::new(".").canonicalize(); }
        fn parent(path: &Path) { path.parent().unwrap_or(Path::new(".")).canonicalize(); }
        fn owned() { PathBuf::from(".").canonicalize(); }
        fn plain(path: &Path) { path.canonicalize(); Path::new(".").join("x"); }
        fn captured(path: &Path) { crate::paths::absolute_path(path); }
    "#;
    let calls = runtime_environment_calls("src/shared.rs", code);
    assert_eq!(calls.len(), 10, "{calls:#?}");
    assert!(calls[6].ends_with("std::path::absolute"), "{calls:#?}");
    assert!(
        calls[7..]
            .iter()
            .all(|call| call.ends_with("relative canonicalize"))
    );
    let calls = runtime_environment_calls("src/tui/bootstrap.rs", code);
    let lines: Vec<_> = calls
        .iter()
        .map(|call| call.split(':').nth(1).unwrap())
        .collect();
    assert_eq!(
        lines,
        ["3", "4", "5", "6", "8", "9", "10", "11"],
        "{calls:#?}"
    );
    assert!(calls[1].ends_with("env::current_exe"));
}

#[test]
fn environment_guard_finds_system_time_zone_lookups() {
    let code = r#"
        fn capture() { jiff::tz::TimeZone::system(); }
        fn stamp() { jiff::tz::TimeZone::system(); }
        fn tried() { TimeZone::try_system(); }
        fn clock() { jiff::Zoned::now(); }
        fn old() { let _ = chrono::Local::now(); }
        use chrono::{DateTime, Local};
        fn text() { let _ = "chrono::Local"; }
        fn owner() { jiff::Timestamp::now().to_zoned(zone); }
    "#;
    let calls = runtime_environment_calls("src/tui/bootstrap.rs", code);
    let lines: Vec<_> = calls
        .iter()
        .map(|call| call.split(':').nth(1).unwrap())
        .collect();
    assert_eq!(lines, ["3", "4", "5", "6", "7"], "{calls:#?}");
}

#[test]
fn startup_exemptions_leave_other_functions_guarded() {
    for (path, startup) in STARTUP_FUNCTIONS {
        let code = format!(
            r#"fn {startup}() {{ std::env::var_os("STARTUP"); std::env::current_dir(); }}
                fn handler() {{ std::env::var_os("RUNTIME"); }}
                fn run() {{ std::env::current_dir(); }}"#
        );
        let calls = runtime_environment_calls(path, &code);
        assert_eq!(calls.len(), 2, "{path}: {calls:?}");
        assert!(calls[0].contains(":2:"), "{path}: {calls:?}");
        assert!(calls[1].contains(":3:"), "{path}: {calls:?}");
        // The exemption names one file: the same function elsewhere is guarded.
        let elsewhere = runtime_environment_calls("src/shared.rs", &code);
        assert_eq!(elsewhere.len(), 4, "{startup}: {elsewhere:?}");
    }
}

#[test]
fn active_wait_switch_is_captured_once_and_off_disables_the_whole_path() {
    use super::{Environment, StartupPaths};
    for (value, enabled) in [(None, true), (Some("on"), true), (Some("off"), false)] {
        let environment = Environment::from_environment(
            StartupPaths::capture(|_| None, Err(std::io::ErrorKind::NotFound.into()), None),
            |name| {
                if name == "PERE_UI_ACTIVE_WAIT" {
                    value.map(Into::into)
                } else {
                    None
                }
            },
        );
        assert_eq!(environment.ui_active_wait, enabled);
    }
}

#[test]
fn wait_hint_is_captured_separately_from_the_whole_feature_switch() {
    use super::{Environment, StartupPaths};
    for (value, expected) in [
        (None, Some(0)),
        (Some("0xf0"), Some(240)),
        (Some("bad"), None),
    ] {
        let environment = Environment::from_environment(
            StartupPaths::capture(|_| None, Err(std::io::ErrorKind::NotFound.into()), None),
            |name| match name {
                "PERE_UI_ACTIVE_WAIT" => Some("off".into()),
                "PERE_UI_WAIT_HINT" => value.map(Into::into),
                _ => None,
            },
        );
        assert!(!environment.ui_active_wait);
        assert_eq!(environment.ui_wait_hint, expected);
    }
}

#[test]
fn scroll_capability_rejects_unknown_transports_and_browser() {
    use super::{Environment, StartupPaths};
    let captured = Environment::from_environment(
        StartupPaths::capture(|_| None, Err(std::io::ErrorKind::NotFound.into()), None),
        |name| match name {
            "TERM" => Some("xterm-kitty".into()),
            "KITTY_WINDOW_ID" => Some("1".into()),
            _ => None,
        },
    );
    assert_eq!(
        captured.terminal.focus_preservation,
        crate::platform::FocusPreservation::Unknown
    );
    assert_eq!(
        captured.terminal.scroll_regions,
        !cfg!(all(target_os = "wasi", target_vendor = "wasmer"))
    );
    assert!(supports_scroll_regions(false, true, None, false, None));
    assert!(supports_scroll_regions(
        false,
        false,
        Some("xterm-kitty"),
        true,
        None
    ));
    assert!(supports_scroll_regions(
        false,
        false,
        Some("xterm-256color"),
        false,
        Some("WezTerm")
    ));
    assert!(!supports_scroll_regions(
        false,
        false,
        Some("xterm-kitty"),
        false,
        None
    ));
    assert!(!supports_scroll_regions(
        false,
        false,
        Some("screen"),
        true,
        Some("WezTerm")
    ));
    assert!(!supports_scroll_regions(
        false,
        false,
        Some("dumb"),
        false,
        Some("WezTerm")
    ));
    assert!(!supports_scroll_regions(
        true,
        true,
        Some("xterm-256color"),
        true,
        Some("WezTerm")
    ));
}

#[cfg(not(target_os = "wasi"))]
#[test]
fn git_config_capture_uses_account_home_when_home_is_absent() {
    if !crate::test_fixtures::run_isolated(
        "tui::bootstrap::tests::git_config_capture_uses_account_home_when_home_is_absent",
        |command| {
            command.env_remove("HOME").env_remove("XDG_CONFIG_HOME");
        },
    ) {
        return;
    }
    // Match the dependency's account fallback, not StartupPaths' HOME field.
    #[allow(deprecated)]
    let home = std::env::home_dir();
    let environment = super::Environment::capture();
    let paths = &environment.paths;
    assert!(std::ptr::eq(
        paths.shared.as_ref(),
        crate::paths::startup_paths().unwrap()
    ));
    assert!(paths.shared.home.is_none());
    assert_eq!(
        paths.shared.git_config[1],
        home.as_ref().map(|home| home.join(".gitconfig"))
    );
    assert_eq!(
        paths.shared.git_config[2],
        home.map(|home| home.join(".config/git/config"))
    );
}

#[test]
fn c1438_card_startup_zoom_keeps_the_canonical_landing() {
    card_startup_section(true, "c1438_card_startup_zoom_keeps_the_canonical_landing");
}

#[test]
fn c1438_card_startup_fast_section_keeps_the_canonical_landing() {
    card_startup_section(
        false,
        "c1438_card_startup_fast_section_keeps_the_canonical_landing",
    );
}

fn card_startup_section(zoom: bool, test: &str) {
    if !run_isolated(&format!("tui::bootstrap::tests::{test}"), |_| {}) {
        return;
    }
    let text = REGION_CARD.replace(
        "First paragraph.",
        &format!(
            "First paragraph.\n{}",
            "Padding paragraph.\n\n".repeat(4000)
        ),
    );
    assert!(text.len() > 64 * 1024);
    let files = FixtureDir::new(&[("card.org", text.as_bytes())]);
    let path = files.path().join("card.org");
    let source = OutlineDocument::from_source(&ORG_MODE, &text, &path);
    assert!(source.body_range().start > 0);
    let local = text.find("* Scope").unwrap();
    let expected = source.body_range().start + local;
    let line = text[..local].bytes().filter(|byte| *byte == b'\n').count();
    let target = InitialTarget::Jump(JumpTarget::Heading("Scope".into()));
    let output = Rc::new(RefCell::new(TestOutput::new()));
    let mut transport = UiOutput::memory(output);
    let initialized = initialize(
        &source,
        &path,
        Some(&target),
        zoom,
        Startup::for_test(),
        &mut transport,
    )
    .unwrap();
    let app = &initialized.runtime.navigation.app;
    assert_eq!(app.source_byte_base(), expected, "zoom={zoom}");
    assert_eq!(app.source_line_base, line);
    assert!(app.view.plain_row(app.cursor).contains("Scope"));
    let point = app.source_point().expect("startup target has a point");
    assert_eq!(point.byte(), expected);
    assert_eq!(point.copied_origin().unwrap().offset, local);
}
