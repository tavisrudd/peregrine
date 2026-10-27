//! Startup-owned editor provider policy and worker-only request preparation.
use super::{editor_launch, EditorLaunch};
use crate::worker::{WorkerJob, WorkerPermit};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::tui) enum TerminalUse {
    None,
    Session,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::tui) enum Completion {
    Detached,
    Await,
}

/// Independent declarations, validated into one executable policy at startup.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::tui) struct Settings {
    pub terminal: Option<TerminalUse>,
    pub completion: Option<Completion>,
    pub describe: bool,
}

/// A terminal lease always lasts until completion or acknowledged cancellation.
/// In particular, Session + Detached cannot be represented here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::tui) enum Policy {
    Detached,
    BackgroundAwait,
    TerminalSession,
}

impl Settings {
    fn policy(self, default: Policy) -> Result<Policy, String> {
        let (default_terminal, default_completion) = match default {
            Policy::Detached => (TerminalUse::None, Completion::Detached),
            Policy::BackgroundAwait => (TerminalUse::None, Completion::Await),
            Policy::TerminalSession => (TerminalUse::Session, Completion::Await),
        };
        let terminal = self.terminal.unwrap_or(default_terminal);
        let completion = self.completion.unwrap_or(default_completion);
        match (terminal, completion) {
            (TerminalUse::None, Completion::Detached) => Ok(Policy::Detached),
            (TerminalUse::None, Completion::Await) => Ok(Policy::BackgroundAwait),
            (TerminalUse::Session, Completion::Await) => Ok(Policy::TerminalSession),
            (TerminalUse::Session, Completion::Detached) => {
                Err("editor: terminal=session requires completion=await".into())
            }
        }
    }
}

/// Only the provider loader knows conventional executable defaults. Positional
/// argument style never supplies terminal or completion authority.
pub(super) fn default_policy(program: &str, arguments: &[String]) -> Policy {
    let has = |flags: &[&str]| arguments.iter().any(|arg| flags.contains(&arg.as_str()));
    match program {
        "emacsclient" if has(&["-t", "--tty", "-nw"]) => Policy::TerminalSession,
        "emacsclient" if has(&["-n", "--no-wait"]) => Policy::Detached,
        "emacsclient" => Policy::BackgroundAwait,
        "code" | "code-insiders" | "codium" | "code-oss" if has(&["-w", "--wait"]) => {
            Policy::BackgroundAwait
        }
        "code" | "code-insiders" | "codium" | "code-oss" => Policy::Detached,
        "gvim" | "mvim" if has(&["-f", "--nofork"]) => Policy::BackgroundAwait,
        "gvim" | "mvim" => Policy::Detached,
        _ => Policy::TerminalSession,
    }
}

/// Immutable provider configuration; no command-path environment lookup.
pub(in crate::tui) struct Provider {
    command: String,
    style: Option<String>,
    settings: Settings,
    default_policy: Policy,
}
impl Provider {
    pub fn capture(
        var: impl Fn(&str) -> Option<String>,
        settings: Settings,
    ) -> Result<Arc<Self>, String> {
        let set = |name| var(name).filter(|value| !value.trim().is_empty());
        let command = set("OV_EDITOR")
            .or_else(|| set("FZFX_EDITOR"))
            .or_else(|| set("EDITOR"))
            .unwrap_or_else(|| super::DEFAULT_EDITOR.into());
        let style = set("FZFX_EDITOR_HANDLE_POS_ARGS_LIKE");
        let launch = editor_launch(
            |name| match name {
                "OV_EDITOR" => Some(command.clone()),
                "FZFX_EDITOR_HANDLE_POS_ARGS_LIKE" => style.clone(),
                _ => None,
            },
            Path::new(""),
            1,
            1,
        )
        .map_err(|error| error.to_string())?;
        Ok(Arc::new(Self {
            command,
            style,
            settings,
            default_policy: launch.policy,
        }))
    }

    /// Filesystem validation and command construction belong to the request's
    /// worker, including wrappers which promise to return immediately.
    fn prepare(
        &self,
        path: &Path,
        line: usize,
        column: usize,
        permit: &WorkerPermit,
    ) -> Result<Prepared, String> {
        permit.check()?;
        if !path.is_file() {
            return Err("file is not available locally".into());
        }
        let mut launch = editor_launch(
            |name| match name {
                "OV_EDITOR" => Some(self.command.clone()),
                "FZFX_EDITOR_HANDLE_POS_ARGS_LIKE" => self.style.clone(),
                _ => None,
            },
            path,
            line,
            column,
        )
        .map_err(|error| error.to_string())?;
        let defaults = if self.settings.describe {
            self.describe(permit)?
        } else {
            Settings::default()
        };
        let policy = Settings {
            terminal: self.settings.terminal.or(defaults.terminal),
            completion: self.settings.completion.or(defaults.completion),
            describe: false,
        }
        .policy(self.default_policy)?;
        launch.policy = policy;
        permit.check()?;
        Ok(Prepared { launch, policy })
    }

    fn describe(&self, permit: &WorkerPermit) -> Result<Settings, String> {
        let words = super::shell_words(&self.command)?;
        let (program, arguments) = words.split_first().ok_or("editor command is empty")?;
        let mut command = std::process::Command::new(program);
        command.args(arguments).arg("--ov-editor-describe");
        let output = permit
            .run_bounded(&mut command, Duration::from_secs(5), 4096, 4096)
            .map_err(|error| error.to_string())?;
        if !output.success() {
            return Err("Editor provider description failed".into());
        }
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Description {
            version: u32,
            terminal: String,
            completion: String,
        }
        let value: Description = serde_json::from_slice(&output.stdout)
            .map_err(|error| format!("Editor provider description: {error}"))?;
        if value.version != 1 {
            return Err("Unsupported editor provider description version".into());
        }
        let terminal = match value.terminal.as_str() {
            "none" => TerminalUse::None,
            "session" => TerminalUse::Session,
            _ => return Err("Editor provider terminal must be none or session".into()),
        };
        let completion = match value.completion.as_str() {
            "detached" => Completion::Detached,
            "await" => Completion::Await,
            _ => return Err("Editor provider completion must be detached or await".into()),
        };
        let settings = Settings {
            terminal: Some(terminal),
            completion: Some(completion),
            describe: false,
        };
        settings.policy(self.default_policy)?;
        Ok(settings)
    }
}

struct Prepared {
    launch: EditorLaunch,
    policy: Policy,
}

pub(in crate::tui) struct Request {
    pub path: PathBuf,
    pub line: usize,
    pub column: usize,
}

/// Shared running handoff: scheduling differs, process and result policy do not.
pub(in crate::tui) struct Handoff {
    pub(super) job: WorkerJob<()>,
}

pub(super) enum HandoffUse {
    Editor,
    Opener,
}

impl Handoff {
    pub(super) fn start(
        mut command: std::process::Command,
        policy: Policy,
        terminal: Option<crate::worker::ReleasedTerminal>,
        usage: HandoffUse,
    ) -> Self {
        let label = match usage {
            HandoffUse::Editor => "Editor",
            HandoffUse::Opener => "Browser opener",
        };
        crate::worker::restore_child_affinity(&mut command);
        let work = move |permit: &WorkerPermit| {
            let ended = if let Some(terminal) = terminal {
                permit.run_terminal(&mut command, terminal, None)
            } else if policy == Policy::Detached {
                permit.run_detached(&mut command, crate::worker::OPEN_DEADLINE)
            } else {
                permit
                    .run_awaiting(&mut command, 16 * 1024, 16 * 1024)
                    .map(|output| output.ended)
            }
            .map_err(|error| error.to_string())?;
            match ended {
                crate::worker::Ended::Exited(status) if status.success() => Ok(()),
                crate::worker::Ended::Exited(status) => {
                    Err(format!("{label} {}", super::exit_description(status)))
                }
                crate::worker::Ended::Cancelled => Err(format!("{label} request cancelled")),
                crate::worker::Ended::TimedOut => Err(format!("{label} request timed out")),
                crate::worker::Ended::Stopped => Err(format!("{label} output exceeded its limit")),
            }
        };
        let job = match usage {
            HandoffUse::Editor => WorkerJob::spawn_service_waking("Editor handoff", work),
            HandoffUse::Opener => {
                WorkerJob::spawn_waking_with("Browser opener", opener_ready, work)
            }
        };
        Self { job }
    }

    pub(super) fn poll(&self) -> Option<Result<(), String>> {
        self.job.poll()
    }
}

fn opener_ready() {
    crate::wake::result_ready_for(crate::wake::EXTERNAL_NOTICES);
}

/// One session-owned request, never a feature-local input or dispatch loop.
pub(in crate::tui) struct Controller {
    _ui: std::marker::PhantomData<std::rc::Rc<()>>,
    provider: Result<Arc<Provider>, String>,
    preparing: Option<WorkerJob<Prepared>>,
    running: Option<Handoff>,
    reclaim: Option<crate::worker::TerminalReclaim>,
    result: Option<Result<(), String>>,
    context: Option<crate::event_trace::Context>,
}

impl Default for Controller {
    fn default() -> Self {
        Self::new(Err("No editor provider configured".into()))
    }
}

pub(in crate::tui) struct Update {
    pub result: Result<(), String>,
    pub resumed: bool,
}

impl Controller {
    pub fn new(provider: Result<Arc<Provider>, String>) -> Self {
        Self {
            _ui: std::marker::PhantomData,
            provider,
            preparing: None,
            running: None,
            reclaim: None,
            result: None,
            context: None,
        }
    }
    pub fn start(&mut self, request: Request) -> Result<(), String> {
        if self.pending() {
            return Err("An editor request is already running".into());
        }
        let provider = self.provider.as_ref().map_err(Clone::clone)?.clone();
        super::super::interaction_context::requested_destination(&request.path);
        self.context = crate::event_trace::current();
        self.preparing = Some(WorkerJob::spawn_waking(
            "Editor preparation",
            move |permit| provider.prepare(&request.path, request.line, request.column, permit),
        ));
        Ok(())
    }
    pub fn pending(&self) -> bool {
        self.preparing.is_some() || self.running.is_some() || self.reclaim.is_some()
    }
    pub fn terminal_owned(&self) -> bool {
        self.reclaim.is_some()
    }
    pub fn holds_event(&self, current: Option<crate::event_trace::Context>) -> bool {
        self.pending()
            && self
                .context
                .zip(current)
                .is_some_and(|(owner, current)| owner.event_id == current.event_id)
    }
    pub fn cancel(&mut self) {
        self.preparing = None;
        self.running = None;
        self.result = self
            .reclaim
            .as_ref()
            .map(|_| Err("Editor request cancelled".into()));
    }
    pub fn poll(
        &mut self,
        output: &mut super::super::presenter::UiOutput,
    ) -> std::io::Result<Option<Update>> {
        if let Some(result) = self.preparing.as_ref().and_then(WorkerJob::poll) {
            self.preparing = None;
            match result {
                Err(error) => {
                    return Ok(Some(Update {
                        result: Err(error),
                        resumed: false,
                    }))
                }
                Ok(prepared) => {
                    let _context = self.context.map(crate::event_trace::context_guard);
                    let terminal = if prepared.policy == Policy::TerminalSession {
                        if let Err(error) = super::leave_terminal(output) {
                            let _ = super::enter_terminal(output);
                            return Err(error);
                        }
                        // SAFETY: the shared session loop gates all terminal
                        // reads and paints while this controller retains reclaim.
                        let (terminal, reclaim) = unsafe { crate::worker::ReleasedTerminal::new() };
                        self.reclaim = Some(reclaim);
                        Some(terminal)
                    } else {
                        None
                    };
                    self.running = Some(Handoff::start(
                        prepared.launch.command,
                        prepared.policy,
                        terminal,
                        HandoffUse::Editor,
                    ));
                }
            }
        }
        if self.result.is_none() {
            self.result = self.running.as_ref().and_then(Handoff::poll);
        }
        let resumed = if let Some(reclaim) = &self.reclaim {
            if !reclaim.restored()? {
                return Ok(None);
            }
            if self.result.is_none() {
                return Ok(None);
            }
            super::enter_terminal(output)?;
            self.reclaim = None;
            true
        } else {
            false
        };
        if let Some(result) = self.result.take() {
            self.running = None;
            self.context = None;
            return Ok(Some(Update { result, resumed }));
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_FIXTURE: AtomicU64 = AtomicU64::new(0);
    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            let path = std::env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_else(std::env::temp_dir)
                .join(".cache/org-view/tests")
                .join(format!(
                    "editor-test-{}-{}",
                    std::process::id(),
                    NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed)
                ));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn waiting_provider_preserves_exact_location_without_blocking_owner_poll() {
        use std::{fs::OpenOptions, io::Write, os::unix::fs::OpenOptionsExt, time::Instant};

        let fixture = Fixture::new();
        let script = fixture.0.join("editor.sh");
        let path = fixture.0.join("source file.org");
        let arguments = fixture.0.join("arguments");
        let release = fixture.0.join("release");
        let ready = fixture.0.join("ready");
        std::fs::write(&path, "* Source\n").unwrap();
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&release)
                .status()
                .unwrap()
                .success(),
            "could not create editor release FIFO"
        );
        // Existence acknowledges a complete payload, not an opened empty file.
        std::fs::write(
            &script,
            format!(
                "printf '%s\\n' \"$@\" > '{}.pending' && mv '{}.pending' '{}' && printf ready > '{}.pending' && mv '{}.pending' '{}' && IFS= read -r released < '{}' && test \"$released\" = release && exit 4\n",
                arguments.display(),
                arguments.display(),
                arguments.display(),
                ready.display(),
                ready.display(),
                ready.display(),
                release.display()
            ),
        )
        .unwrap();
        let provider = Provider::capture(
            |key| match key {
                "OV_EDITOR" => Some(format!("sh '{}'", script.display())),
                "FZFX_EDITOR_HANDLE_POS_ARGS_LIKE" => Some("emacs".into()),
                _ => None,
            },
            Settings {
                terminal: Some(TerminalUse::None),
                completion: Some(Completion::Await),
                describe: false,
            },
        )
        .unwrap();
        let mut controller = Controller::new(Ok(provider));
        controller
            .start(Request {
                path: path.clone(),
                line: 9,
                column: 4,
            })
            .unwrap();
        let mut output = super::super::super::presenter::UiOutput::stdout();
        // The former fixture shared one five-second deadline across preparation,
        // child startup, the held-child interval and result collection. These
        // gates make that ordering explicit; acknowledgement, not elapsed time,
        // establishes each phase.
        let preparation_watchdog = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(update) = controller.poll(&mut output).unwrap() {
                panic!(
                    "editor preparation failed before launch: {:?}",
                    update.result
                );
            }
            if controller.preparing.is_none() {
                break;
            }
            assert!(
                Instant::now() < preparation_watchdog,
                "editor preparation publication stalled"
            );
            std::thread::yield_now();
        }
        assert!(controller.running.is_some(), "editor child was not started");
        assert!(!controller.terminal_owned());
        let expected = format!("+9:4\n{}\n", path.display());
        let child_watchdog = Instant::now() + Duration::from_secs(5);
        while !ready.is_file() {
            assert!(
                Instant::now() < child_watchdog,
                "editor child did not acknowledge complete arguments"
            );
            std::thread::yield_now();
        }
        assert_eq!(std::fs::read_to_string(&arguments).unwrap(), expected);
        assert_eq!(std::fs::read_to_string(&ready).unwrap(), "ready");
        assert!(controller.running.as_ref().unwrap().poll().is_none());
        assert!(!controller.terminal_owned());
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..32 {
                assert!(controller.poll(&mut output).unwrap().is_none());
            }
        });
        assert_eq!(allocations, 0);
        let release_watchdog = Instant::now() + Duration::from_secs(5);
        let mut release_writer = loop {
            match OpenOptions::new()
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&release)
            {
                Ok(writer) => break writer,
                Err(error) if error.raw_os_error() == Some(libc::ENXIO) => {
                    assert!(
                        Instant::now() < release_watchdog,
                        "editor child did not open the release FIFO"
                    );
                    std::thread::yield_now();
                }
                Err(error) => panic!("could not open editor release FIFO: {error}"),
            }
        };
        release_writer.write_all(b"release\n").unwrap();
        let result_watchdog = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(result) = controller.running.as_ref().unwrap().poll() {
                controller.result = Some(result);
                break;
            }
            assert!(
                Instant::now() < result_watchdog,
                "editor result publication stalled"
            );
            std::thread::yield_now();
        }
        let result = controller.poll(&mut output).unwrap().unwrap();
        assert!(!result.resumed);
        assert!(result.result.unwrap_err().contains("status 4"));
        assert!(!controller.pending());
    }

    #[test]
    fn cancelled_background_request_reaps_its_owned_process() {
        let fixture = Fixture::new();
        let script = fixture.0.join("editor.sh");
        let source = fixture.0.join("source.org");
        let pid_file = fixture.0.join("pid");
        std::fs::write(&source, "* Source\n").unwrap();
        std::fs::write(
            &script,
            format!(
                "echo $$ > '{}'; while :; do sleep 1; done\n",
                pid_file.display()
            ),
        )
        .unwrap();
        let provider = Provider::capture(
            |key| (key == "OV_EDITOR").then(|| format!("sh '{}'", script.display())),
            Settings {
                terminal: Some(TerminalUse::None),
                completion: Some(Completion::Await),
                describe: false,
            },
        )
        .unwrap();
        let mut controller = Controller::new(Ok(provider));
        controller
            .start(Request {
                path: source,
                line: 1,
                column: 1,
            })
            .unwrap();
        let mut output = super::super::super::presenter::UiOutput::stdout();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let pid = super::super::tests::link_handoff::wait_for_pid(&pid_file, deadline, || {
            assert!(controller.poll(&mut output).unwrap().is_none());
        })
        .unwrap();
        controller.cancel();
        assert!(!controller.pending());
        loop {
            // SAFETY: signal zero only inspects this test's recorded child PID.
            if unsafe { libc::kill(pid, 0) } < 0 {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "cancelled editor was not reaped"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn completion_and_terminal_declarations_are_independent_and_validated() {
        for (terminal, completion, expected) in [
            (TerminalUse::None, Completion::Detached, Policy::Detached),
            (
                TerminalUse::None,
                Completion::Await,
                Policy::BackgroundAwait,
            ),
            (
                TerminalUse::Session,
                Completion::Await,
                Policy::TerminalSession,
            ),
        ] {
            assert_eq!(
                Settings {
                    terminal: Some(terminal),
                    completion: Some(completion),
                    describe: false,
                }
                .policy(Policy::TerminalSession),
                Ok(expected)
            );
        }
        assert!(Settings {
            terminal: Some(TerminalUse::Session),
            completion: Some(Completion::Detached),
            describe: false,
        }
        .policy(Policy::Detached)
        .is_err());
        assert_eq!(
            Settings::default().policy(Policy::TerminalSession),
            Ok(Policy::TerminalSession)
        );
        assert_eq!(
            Settings::default().policy(Policy::Detached),
            Ok(Policy::Detached)
        );
    }
}
