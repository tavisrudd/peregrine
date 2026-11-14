//! Startup-owned editor provider policy and worker-only request preparation.
use super::{EditorLaunch, editor_launch};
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
        let command = set("PERE_EDITOR")
            .or_else(|| set("FZFX_EDITOR"))
            .or_else(|| set("EDITOR"))
            .unwrap_or_else(|| super::DEFAULT_EDITOR.into());
        let style = set("FZFX_EDITOR_HANDLE_POS_ARGS_LIKE");
        let launch = editor_launch(
            |name| match name {
                "PERE_EDITOR" => Some(command.clone()),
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
                "PERE_EDITOR" => Some(self.command.clone()),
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
        command.args(arguments).arg("--pere-editor-describe");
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
                    }));
                }
                Ok(prepared) => {
                    let _context = self.context.map(crate::event_trace::context_guard);
                    let terminal = if prepared.policy == Policy::TerminalSession {
                        let release = match super::release_for_worker(output) {
                            Ok(release) => release,
                            Err(error) => {
                                let _ = super::enter_terminal(output);
                                return Err(error);
                            }
                        };
                        // The session loop gates reads and paints until reclaim.
                        let (terminal, reclaim) = crate::worker::ReleasedTerminal::new(release);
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
mod tests;
