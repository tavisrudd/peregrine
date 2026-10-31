//! Handing the terminal to other programs: editors, job-control suspend and
//! URL openers.
//!
//! The interactive session owns raw input and either the alternate screen or
//! an inline region. [`enter_terminal`] and [`leave_terminal`] are the only
//! places that switch those modes, so startup, exit, a terminal editor and
//! `C-z` share one path. [`with_terminal_released`] restores the shell's
//! terminal while another program runs; the caller then repaints the UI.

pub(super) mod editor;

use crate::worker::TerminalRelease;
use crossterm::{
    cursor::{Hide, Show},
    event::{
        DisableFocusChange, DisableMouseCapture, EnableFocusChange, EnableMouseCapture,
        KeyboardEnhancementFlags, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
    },
    execute,
    style::Print,
    terminal::{self, EnterAlternateScreen, LeaveAlternateScreen},
};
use std::{
    ffi::OsStr,
    io::{self, Write},
    path::{Path, PathBuf},
    process::{Command, ExitStatus},
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex, PoisonError,
    },
    time::Duration,
};

#[cfg(test)]
use std::process::Stdio;

const LINK_HANDOFF_LIMIT: Duration = Duration::from_secs(5);
const LINK_HANDOFF_STDOUT_LIMIT: usize = 64 * 1024;
const LINK_HANDOFF_STDERR_LIMIT: usize = 16 * 1024;

/// The terminal operations beyond escape sequences, separate so tests can
/// count them without touching the real terminal.
trait TerminalControl {
    fn tmux(&self) -> bool {
        false
    }
    fn enable_raw(&mut self) -> io::Result<()>;
    fn disable_raw(&mut self) -> io::Result<()>;
    fn discard_input(&mut self);
    /// Prepare the presentation and answer whether it uses the alternate screen.
    fn prepare(&mut self, _output: &mut impl Write) -> io::Result<bool> {
        Ok(true)
    }
    /// Restore any presentation state, including a partially prepared region.
    fn pending_restore(&self) -> bool {
        false
    }
    fn restore(&mut self, _output: &mut impl Write) -> io::Result<()> {
        Ok(())
    }
}

/// The controlling terminal.
struct Tty<'a> {
    presentation: &'a mut super::terminal_region::Presentation,
    tmux: bool,
}

impl TerminalControl for Tty<'_> {
    fn tmux(&self) -> bool {
        self.tmux
    }
    fn enable_raw(&mut self) -> io::Result<()> {
        terminal::enable_raw_mode()
    }

    fn disable_raw(&mut self) -> io::Result<()> {
        terminal::disable_raw_mode()
    }

    #[cfg(unix)]
    fn discard_input(&mut self) {
        // crossterm reads keys from /dev/tty when stdin is not a terminal,
        // so flush that device rather than stdin.
        if let Ok(tty) = std::fs::File::open("/dev/tty") {
            #[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
            let _ = rustix::termios::tcflush(&tty, rustix::termios::QueueSelector::IFlush);
            #[cfg(all(target_os = "wasi", target_vendor = "wasmer"))]
            {
                use std::os::fd::AsRawFd;
                // SAFETY: the descriptor is open for the duration of the call.
                unsafe { libc::tcflush(tty.as_raw_fd(), libc::TCIFLUSH) };
            }
        }
    }

    #[cfg(not(unix))]
    fn discard_input(&mut self) {}

    fn prepare(&mut self, output: &mut impl Write) -> io::Result<bool> {
        self.presentation.enter(output)
    }

    fn pending_restore(&self) -> bool {
        self.presentation.inline.is_some()
    }
    fn restore(&mut self, output: &mut impl Write) -> io::Result<()> {
        self.presentation.leave(output)
    }
}

/// Which of the session's terminal modes are in force. The terminal is
/// process-wide, so one instance, [`MODES`], tracks it; leaving touches only
/// what entering set up, so a failed start or a second leave writes nothing.
mod terminal_modes {
    use super::*;
    pub(super) struct TerminalModes {
        pub(super) raw: AtomicBool,
        pub(super) features: AtomicBool,
        pub(super) alternate: AtomicBool,
    }

    pub(super) static MODES: TerminalModes = TerminalModes::new();

    impl TerminalModes {
        const fn new() -> Self {
            Self {
                raw: AtomicBool::new(false),
                features: AtomicBool::new(false),
                alternate: AtomicBool::new(false),
            }
        }

        #[cfg(test)]
        pub(super) fn fixture() -> Self {
            Self::new()
        }

        pub(super) fn enter(
            &self,
            output: &mut impl Write,
            tty: &mut impl TerminalControl,
        ) -> io::Result<()> {
            if !self.raw.load(Ordering::Acquire) {
                tty.enable_raw()?;
                self.raw.store(true, Ordering::Release);
            }
            // The UI decoder reads cursor replies through the ring. Resume after
            // raw mode is restored, before inline allocation can issue its query.
            super::super::key_input::terminal_active(true);
            if !self.features.load(Ordering::Acquire) {
                let alternate = tty.prepare(output)?;
                if alternate {
                    self.alternate.store(true, Ordering::Release);
                    execute!(output, EnterAlternateScreen)?;
                }
                // The write may stop partway through; guard cleanup still needs
                // to restore every mode it could have enabled.
                self.features.store(true, Ordering::Release);
                execute!(
                    output,
                    PushKeyboardEnhancementFlags(
                        KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
                            | KeyboardEnhancementFlags::REPORT_EVENT_TYPES
                            | KeyboardEnhancementFlags::REPORT_ALTERNATE_KEYS
                            | KeyboardEnhancementFlags::REPORT_ALL_KEYS_AS_ESCAPE_CODES,
                    ),
                    EnableMouseCapture,
                    EnableFocusChange,
                    Print("\x1b[?1003h"),
                    // Bracketed paste is required for terminals to emit one
                    // Event::Paste instead of ordinary key events.
                    Print("\x1b[?2004h"),
                    Hide
                )?;
            }
            Ok(())
        }

        pub(super) fn leave(
            &self,
            output: &mut impl Write,
            tty: &mut impl TerminalControl,
        ) -> io::Result<Option<TerminalRelease>> {
            let was_raw = self.raw.swap(false, Ordering::AcqRel);
            let raw = if was_raw { tty.disable_raw() } else { Ok(()) };
            let tmux = tty.tmux();
            let features = if self.features.swap(false, Ordering::AcqRel) {
                let written = execute!(
                    output,
                    Print("\x1b[?1003l"),
                    Print("\x1b[?2004l"),
                    Print(super::super::presenter::pointer_shape_sequence(false, tmux)),
                    PopKeyboardEnhancementFlags,
                    DisableFocusChange,
                    DisableMouseCapture,
                    Show,
                    // The presenter turns autowrap off while it writes a frame;
                    // a panic or write error mid-frame must not leave it off.
                    Print("\x1b[?7h")
                );
                // With REPORT_EVENT_TYPES pushed, the terminal reports the
                // release of the key that got us here (z of C-z, Enter of M-RET)
                // as an escape sequence. Over a slow link that release can
                // arrive after the pop, and the shell or editor that takes the
                // terminal next would read it as typed text. Discard whatever
                // input is pending once the flags are gone.
                tty.discard_input();
                written
            } else {
                Ok(())
            };
            let alternate = if self.alternate.swap(false, Ordering::AcqRel) {
                execute!(output, LeaveAlternateScreen)
            } else {
                Ok(())
            };
            let presentation = if was_raw || tty.pending_restore() {
                tty.restore(output)
            } else {
                Ok(())
            };
            raw.and(features).and(alternate).and(presentation)?;
            Ok(was_raw.then(TerminalRelease::new))
        }

        pub(super) fn released<T>(
            &self,
            output: &mut impl Write,
            tty: &mut impl TerminalControl,
            body: impl FnOnce() -> T,
        ) -> io::Result<T> {
            if let Err(error) = self.leave(output, tty) {
                let _ = self.enter(output, tty);
                return Err(error);
            }
            let value = body();
            self.enter(output, tty)?;
            Ok(value)
        }
    }
}

#[cfg(test)]
use terminal_modes::TerminalModes;
use terminal_modes::MODES;
/// Put the terminal in the session's modes: raw input, its presentation,
/// kitty keyboard flags, mouse and focus reporting, and a hidden cursor.
/// Modes already in force are left alone.
pub(super) fn enter_terminal(output: &mut super::presenter::UiOutput) -> io::Result<()> {
    output.with_presentation(|output, presentation| {
        let tmux = output.tmux;
        MODES.enter(output, &mut Tty { presentation, tmux })
    })?;
    Ok(())
}

/// Undo what [`enter_terminal`] set up, and nothing else. Every step runs
/// even when an earlier one fails.
pub(super) fn leave_terminal(output: &mut super::presenter::UiOutput) -> io::Result<()> {
    leave_terminal_modes(output).map(|_| ())
}

fn leave_terminal_modes(
    output: &mut super::presenter::UiOutput,
) -> io::Result<Option<TerminalRelease>> {
    super::key_input::terminal_active(false);
    super::key_input::invalidate_terminal_region();
    output.with_presentation(|output, presentation| {
        let tmux = output.tmux;
        MODES.leave(output, &mut Tty { presentation, tmux })
    })
}

/// Release an active presentation and grant one worker loan.
pub(super) fn release_for_worker(
    output: &mut super::presenter::UiOutput,
) -> io::Result<TerminalRelease> {
    leave_terminal_modes(output)?.ok_or_else(|| io::Error::other("terminal session was not active"))
}

/// Run `body` with the terminal handed back to the shell, then take it again.
/// The screen contents are lost; the caller must repaint everything. When
/// the terminal cannot be released, `body` does not run, the session modes
/// are restored as far as possible, and the release error is returned.
pub(super) fn with_terminal_released<T>(
    output: &mut super::presenter::UiOutput,
    body: impl FnOnce() -> T,
) -> io::Result<T> {
    super::key_input::terminal_active(false);
    super::key_input::invalidate_terminal_region();
    output.with_presentation(|output, presentation| {
        let tmux = output.tmux;
        MODES.released(output, &mut Tty { presentation, tmux }, body)
    })
}

/// Stop this process as a shell's `C-z` would, returning once it continues.
/// The signal goes to the whole process group, as vim and Emacs send it, so
/// a wrapper that did not exec (`sh -c 'pere x.org; echo done'`, `cargo run`)
/// stops too and the shell gets its prompt back. In an orphaned process
/// group, where no shell could resume it, the kernel ignores the stop and
/// this returns at once.
#[cfg(unix)]
pub(super) fn stop_self() -> io::Result<()> {
    rustix::process::kill_current_process_group(rustix::process::Signal::TSTP).map_err(Into::into)
}

#[cfg(not(unix))]
pub(super) fn stop_self() -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "suspend needs job control",
    ))
}

/// The program that opens a URL in the desktop's browser.
pub(super) const URL_OPENER: &str = if cfg!(target_os = "macos") {
    "open"
} else {
    "xdg-open"
};

/// Session ownership survives the temporary admission result returned to UI.
#[derive(Default)]
pub(super) struct OpenerRequests {
    next_id: u64,
    pending: Vec<OpenerRequest>,
    #[cfg(test)]
    pub(super) collections: usize,
}

struct OpenerRequest {
    id: u64,
    target: String,
    handoff: editor::Handoff,
}

pub(super) struct OpenerCompletion {
    pub context: Option<crate::event_trace::Context>,
    pub id: u64,
    pub target: String,
    pub result: Result<(), String>,
}

impl OpenerRequests {
    pub fn open_url(&mut self, url: String) -> u64 {
        let mut command = Command::new(URL_OPENER);
        command.arg(&url);
        self.start(url, command)
    }

    fn start(&mut self, target: String, command: Command) -> u64 {
        self.next_id += 1;
        let id = self.next_id;
        self.pending.push(OpenerRequest {
            id,
            target,
            handoff: editor::Handoff::start(
                command,
                editor::Policy::Detached,
                None,
                editor::HandoffUse::Opener,
            ),
        });
        id
    }

    /// Called only after an external-result notification, never per input turn.
    pub fn collect(&mut self) -> Vec<OpenerCompletion> {
        #[cfg(test)]
        {
            self.collections += 1;
        }
        let mut completed = Vec::new();
        let mut index = 0;
        while index < self.pending.len() {
            if let Some(result) = self.pending[index].handoff.poll() {
                let request = self.pending.swap_remove(index);
                completed.push(OpenerCompletion {
                    context: request.handoff.job.initiating_context(),
                    id: request.id,
                    target: request.target,
                    result,
                });
            } else {
                index += 1;
            }
        }
        completed
    }
}

#[cfg(test)]
pub(super) fn opener_wake_fixture(owner: &mut OpenerRequests, command: Command) {
    let context = crate::event_trace::Context::root(crate::event_trace::new_event_id());
    let guard = crate::event_trace::context_guard(context);
    owner.start("epoch target".into(), command);
    assert_eq!(
        owner.pending[0].handoff.job.initiating_context(),
        Some(context)
    );
    drop(guard);
    owner.pending[0].handoff.job.wait_ready();
}

#[cfg(test)]
pub(crate) fn opener_reuse_fixture(url: &str, observe: impl FnOnce()) {
    let mut owner = OpenerRequests::default();
    owner.open_url(url.to_owned());
    assert!(
        owner.collect().is_empty(),
        "blocked launcher completed early"
    );
    observe();
    owner.pending[0].handoff.job.wait_ready();
    let completed = owner.collect();
    assert_eq!(completed.len(), 1);
    assert!(completed[0].result.is_ok());
    assert!(owner.collect().is_empty());
}

#[cfg(test)]
pub(crate) fn opener_overlap_fixture(url: &str, mut observe: impl FnMut()) {
    let mut owner = OpenerRequests::default();
    let first = owner.open_url(url.to_owned());
    let second = owner.open_url(url.to_owned());
    assert_ne!(first, second);
    observe();
    observe();
    for request in &mut owner.pending {
        request.handoff.job.wait_ready();
    }
    let completed = owner.collect();
    assert_eq!(completed.len(), 2);
    assert!(completed.iter().all(|result| result.result.is_ok()));
    assert!(owner.collect().is_empty());
}

#[cfg(test)]
pub(crate) fn opener_shutdown_fixture<T>(url: &str, observe: impl FnOnce() -> T) -> T {
    let mut owner = OpenerRequests::default();
    owner.open_url(url.to_owned());
    let held = observe();
    drop(owner);
    held
}

#[cfg(test)]
pub(crate) fn opener_timeout_fixture<T>(url: &str, observe: impl FnOnce() -> T) {
    let mut owner = OpenerRequests::default();
    owner.open_url(url.to_owned());
    let _held = observe();
    owner.pending[0].handoff.job.wait_ready();
    let completed = owner.collect();
    assert_eq!(completed.len(), 1);
    assert_eq!(
        completed[0].result,
        Err("Browser opener request timed out".into())
    );
    assert!(owner.collect().is_empty());
}

#[cfg(test)]
pub(crate) fn detached_opener_fixture(command: Command) -> Result<(), String> {
    let mut owner = OpenerRequests::default();
    owner.start("detached browser".into(), command);
    owner.pending[0].handoff.job.wait_ready();
    owner.collect().pop().unwrap().result
}

/// The directory external link handlers resolve `path`'s links against. A
/// bare relative name such as `x.org` has an empty parent: use `.`.
pub(super) fn link_directory(
    permit: &crate::worker::WorkerPermit,
    path: &Path,
) -> io::Result<PathBuf> {
    check_link_permit(permit)?;
    let directory = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .canonicalize()?;
    check_link_permit(permit)?;
    Ok(directory)
}

/// Hand an Org link to Emacs from a worker that owns the blocking operation.
pub(super) fn follow_link(
    permit: &crate::worker::WorkerPermit,
    path: &Path,
    target: &str,
) -> io::Result<()> {
    follow_link_with_program(permit, path, target, OsStr::new("emacsclient"))
}

fn follow_link_with_program(
    permit: &crate::worker::WorkerPermit,
    path: &Path,
    target: &str,
    program: &OsStr,
) -> io::Result<()> {
    let directory = link_directory(permit, path)?;
    let mut directory = directory.to_string_lossy().into_owned();
    directory.push('/');
    let expression = format!(
        "(progn (require 'org) (let ((default-directory {})) (org-link-open-from-string {})))",
        elisp_string(&directory),
        elisp_string(&format!("[[{target}]]"))
    );
    check_link_permit(permit)?;
    let mut command = Command::new(program);
    command.args(["-n", "--eval", &expression]);
    let result = permit.run_bounded(
        &mut command,
        LINK_HANDOFF_LIMIT,
        LINK_HANDOFF_STDOUT_LIMIT,
        LINK_HANDOFF_STDERR_LIMIT,
    )?;
    match result.ended {
        crate::worker::Ended::Exited(status) if status.success() => Ok(()),
        crate::worker::Ended::Exited(_) => Err(io::Error::other(pere_text::external_message(
            &result.stderr,
        ))),
        crate::worker::Ended::TimedOut => Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "emacsclient timed out",
        )),
        crate::worker::Ended::Cancelled => Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "emacsclient cancelled",
        )),
        crate::worker::Ended::Stopped => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "emacsclient output exceeded its limit",
        )),
    }
}

fn check_link_permit(permit: &crate::worker::WorkerPermit) -> io::Result<()> {
    permit.check().map_err(|message| {
        let kind = if message == "cancelled" {
            io::ErrorKind::Interrupted
        } else {
            io::ErrorKind::TimedOut
        };
        io::Error::new(kind, message)
    })
}

/// Escape text as one Elisp string literal.
pub(super) fn elisp_string(text: &str) -> String {
    let mut result = String::from("\"");
    for ch in text.chars() {
        match ch {
            '\\' => result.push_str("\\\\"),
            '"' => result.push_str("\\\""),
            '\n' => result.push_str("\\n"),
            '\r' => result.push_str("\\r"),
            _ => result.push(ch),
        }
    }
    result.push('"');
    result
}

/// Failures of detached programs and advisory CPU-restoration notices,
/// delivered to the echo area and `*log*` through the existing notice queue.
fn notices() -> &'static (
    crate::worker::UiSender<String>,
    Mutex<crate::worker::UiReceiver<String>>,
) {
    static NOTICES: std::sync::OnceLock<(
        crate::worker::UiSender<String>,
        Mutex<crate::worker::UiReceiver<String>>,
    )> = std::sync::OnceLock::new();
    NOTICES.get_or_init(|| {
        let (send, receive) = crate::worker::ui_channel(crate::wake::EXTERNAL_NOTICES);
        (send, Mutex::new(receive))
    })
}

/// Take the queued failure notices of detached programs.
pub(super) fn take_notices() -> Vec<String> {
    if !notices().0.has_pending() {
        return Vec::new();
    }
    notices()
        .1
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .try_iter()
        .collect()
}

pub(super) fn push_notice(notice: String) {
    let _ = notices().0.publish(notice);
}

const DEFAULT_EDITOR: &str = "emacsclient --no-wait";

/// An editor command ready to run.
pub(super) struct EditorLaunch {
    pub(super) command: Command,
    pub(super) policy: editor::Policy,
}

/// Pure source compatibility. File existence remains a launch-time check.
pub(super) fn editor_source_supported(
    path: &Path,
    resource: &crate::resource::ResourceData,
) -> bool {
    !crate::paths::is_stdin_buffer(path) && resource.has_physical_origin()
}

/// Build the editor command for `path` at `line` and `column` from
/// `PERE_EDITOR`, `FZFX_EDITOR`, `EDITOR` (the first that is set and not
/// blank) or `emacsclient --no-wait`. `var` reads the environment.
pub(super) fn editor_launch(
    var: impl Fn(&str) -> Option<String>,
    path: &Path,
    line: usize,
    column: usize,
) -> io::Result<EditorLaunch> {
    let set = |name: &str| var(name).filter(|value| !value.trim().is_empty());
    let configured = set("PERE_EDITOR")
        .or_else(|| set("FZFX_EDITOR"))
        .or_else(|| set("EDITOR"))
        .unwrap_or_else(|| DEFAULT_EDITOR.to_owned());
    let words = shell_words(&configured).map_err(|error| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("editor command: {error}"),
        )
    })?;
    let Some((program, arguments)) = words.split_first() else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "editor command is empty",
        ));
    };
    let name = Path::new(program)
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let style = set("FZFX_EDITOR_HANDLE_POS_ARGS_LIKE").unwrap_or_else(|| name.clone());
    let policy = editor::default_policy(&name, arguments);
    let (line, column) = (line.max(1), column.max(1));
    let mut command = Command::new(program);
    command.args(arguments);
    match style.as_str() {
        "emacs" | "emacsclient" | "mg" | "micro" | "kak" | "jed" | "mcedit" => {
            command.arg(format!("+{line}:{column}"));
        }
        "nano" | "pico" => {
            command.arg(format!("+{line},{column}"));
        }
        "vim" | "nvim" | "vi" | "view" | "gvim" => {
            command.arg(format!("+call cursor({line},{column})"));
        }
        "code" | "code-insiders" | "codium" | "code-oss" => {
            command.arg("--goto");
            command.arg(format!("{}:{line}:{column}", path.display()));
            return Ok(EditorLaunch { command, policy });
        }
        _ => {}
    }
    command.arg(path);
    Ok(EditorLaunch { command, policy })
}

fn exit_description(status: ExitStatus) -> String {
    match status.code() {
        Some(code) => format!("exited with status {code}"),
        None => "was killed by a signal".to_owned(),
    }
}

/// Split a command line into words as a POSIX shell does, without
/// expansions: blanks separate words, single quotes keep everything
/// literally, double quotes keep everything but `\` before `\`, `"`, `$` and
/// `` ` ``, and a backslash outside quotes keeps the next character.
pub(super) fn shell_words(line: &str) -> Result<Vec<String>, &'static str> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut chars = line.chars();
    while let Some(ch) = chars.next() {
        match ch {
            ' ' | '\t' | '\n' => {
                if in_word {
                    words.push(std::mem::take(&mut word));
                    in_word = false;
                }
            }
            '\'' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('\'') => break,
                        Some(ch) => word.push(ch),
                        None => return Err("unterminated single quote"),
                    }
                }
            }
            '"' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('"') => break,
                        Some('\\') => match chars.next() {
                            Some(next @ ('\\' | '"' | '$' | '`')) => word.push(next),
                            Some('\n') => {}
                            Some(next) => {
                                word.push('\\');
                                word.push(next);
                            }
                            None => return Err("unterminated double quote"),
                        },
                        Some(ch) => word.push(ch),
                        None => return Err("unterminated double quote"),
                    }
                }
            }
            '\\' => match chars.next() {
                // A backslash-newline joins lines and adds nothing.
                Some('\n') => {}
                Some(next) => {
                    in_word = true;
                    word.push(next);
                }
                None => return Err("trailing backslash"),
            },
            _ => {
                in_word = true;
                word.push(ch);
            }
        }
    }
    if in_word {
        words.push(word);
    }
    Ok(words)
}

#[cfg(test)]
mod tests;
