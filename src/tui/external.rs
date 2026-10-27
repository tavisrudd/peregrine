//! Handing the terminal to other programs: editors, job-control suspend and
//! URL openers.
//!
//! The interactive session owns raw input and either the alternate screen or
//! an inline region. [`enter_terminal`] and [`leave_terminal`] are the only
//! places that switch those modes, so startup, exit, a terminal editor and
//! `C-z` share one path. [`with_terminal_released`] restores the shell's
//! terminal while another program runs; the caller then repaints the UI.

pub(super) mod editor;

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
        use std::os::fd::AsRawFd;
        // crossterm reads keys from /dev/tty when stdin is not a terminal,
        // so flush that device rather than stdin.
        if let Ok(tty) = std::fs::File::open("/dev/tty") {
            // SAFETY: the descriptor is open for the duration of the call.
            unsafe { libc::tcflush(tty.as_raw_fd(), libc::TCIFLUSH) };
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
struct TerminalModes {
    raw: AtomicBool,
    features: AtomicBool,
    alternate: AtomicBool,
}

static MODES: TerminalModes = TerminalModes::new();

impl TerminalModes {
    const fn new() -> Self {
        Self {
            raw: AtomicBool::new(false),
            features: AtomicBool::new(false),
            alternate: AtomicBool::new(false),
        }
    }

    fn enter(&self, output: &mut impl Write, tty: &mut impl TerminalControl) -> io::Result<()> {
        if !self.raw.load(Ordering::Acquire) {
            tty.enable_raw()?;
            self.raw.store(true, Ordering::Release);
        }
        // The UI decoder reads cursor replies through the ring. Resume after
        // raw mode is restored, before inline allocation can issue its query.
        super::key_input::terminal_active(true);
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

    fn leave(&self, output: &mut impl Write, tty: &mut impl TerminalControl) -> io::Result<()> {
        let was_raw = self.raw.swap(false, Ordering::AcqRel);
        let raw = if was_raw { tty.disable_raw() } else { Ok(()) };
        let tmux = tty.tmux();
        let features = if self.features.swap(false, Ordering::AcqRel) {
            let written = execute!(
                output,
                Print("\x1b[?1003l"),
                Print("\x1b[?2004l"),
                Print(super::presenter::pointer_shape_sequence(false, tmux)),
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
        raw.and(features).and(alternate).and(presentation)
    }

    fn released<T>(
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
    super::key_input::terminal_active(false);
    super::key_input::invalidate_terminal_region();
    output.with_presentation(|output, presentation| {
        let tmux = output.tmux;
        MODES.leave(output, &mut Tty { presentation, tmux })
    })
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
/// a wrapper that did not exec (`sh -c 'ov x.org; echo done'`, `cargo run`)
/// stops too and the shell gets its prompt back. In an orphaned process
/// group, where no shell could resume it, the kernel ignores the stop and
/// this returns at once.
#[cfg(unix)]
pub(super) fn stop_self() -> io::Result<()> {
    // SAFETY: `kill` has no memory-safety preconditions; pid 0 names this
    // process group, and SIGTSTP keeps its default action (stop), which
    // returns here on SIGCONT.
    if unsafe { libc::kill(0, libc::SIGTSTP) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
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
        crate::worker::Ended::Exited(_) => {
            Err(io::Error::other(ov_text::external_message(&result.stderr)))
        }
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
/// `OV_EDITOR`, `FZFX_EDITOR`, `EDITOR` (the first that is set and not
/// blank) or `emacsclient --no-wait`. `var` reads the environment.
pub(super) fn editor_launch(
    var: impl Fn(&str) -> Option<String>,
    path: &Path,
    line: usize,
    column: usize,
) -> io::Result<EditorLaunch> {
    let set = |name: &str| var(name).filter(|value| !value.trim().is_empty());
    let configured = set("OV_EDITOR")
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
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn launch(vars: &[(&str, &str)]) -> EditorLaunch {
        let vars: HashMap<String, String> = vars
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect();
        editor_launch(
            |name| vars.get(name).cloned(),
            Path::new("/work/notes.org"),
            12,
            3,
        )
        .unwrap()
    }

    fn argv(launch: &EditorLaunch) -> Vec<String> {
        std::iter::once(launch.command.get_program())
            .chain(launch.command.get_args())
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn shell_words_follow_quoting_rules() {
        assert_eq!(
            shell_words("emacsclient -a '' -c").unwrap(),
            ["emacsclient", "-a", "", "-c"]
        );
        assert_eq!(
            shell_words(r#"  "/opt/My Editor/bin/ed"  --flag=a\ b "x\"y\$z\q" "#).unwrap(),
            ["/opt/My Editor/bin/ed", "--flag=a b", r#"x"y$z\q"#]
        );
        assert_eq!(shell_words("a'b'\"c\"d").unwrap(), ["abcd"]);
        assert_eq!(
            shell_words("vim \\\n -u NONE").unwrap(),
            ["vim", "-u", "NONE"]
        );
        assert_eq!(shell_words("vim\\\n").unwrap(), ["vim"]);
        assert_eq!(shell_words("a\\\nb").unwrap(), ["ab"]);
        assert_eq!(shell_words("vim '' \\ ").unwrap(), ["vim", "", " "]);
        assert_eq!(shell_words("   ").unwrap(), Vec::<String>::new());
        assert!(shell_words("vim 'open").is_err());
        assert!(shell_words("vim \"open").is_err());
        assert!(shell_words("vim \\").is_err());
    }

    #[test]
    fn blank_editor_variables_count_as_unset() {
        let editor = launch(&[("OV_EDITOR", ""), ("FZFX_EDITOR", "  "), ("EDITOR", "nvim")]);
        assert_eq!(
            argv(&editor),
            ["nvim", "+call cursor(12,3)", "/work/notes.org"]
        );
        assert_eq!(editor.policy, editor::Policy::TerminalSession);
        let default = launch(&[("OV_EDITOR", ""), ("EDITOR", "")]);
        assert_eq!(
            argv(&default),
            ["emacsclient", "--no-wait", "+12:3", "/work/notes.org"]
        );
        assert_eq!(default.policy, editor::Policy::Detached);
        let styled = launch(&[("EDITOR", "nano"), ("FZFX_EDITOR_HANDLE_POS_ARGS_LIKE", "")]);
        assert_eq!(argv(&styled), ["nano", "+12,3", "/work/notes.org"]);
    }

    #[test]
    fn quoted_editor_arguments_survive() {
        let editor = launch(&[("OV_EDITOR", "emacsclient -a '' -t")]);
        assert_eq!(
            argv(&editor),
            ["emacsclient", "-a", "", "-t", "+12:3", "/work/notes.org"]
        );
        assert_eq!(editor.policy, editor::Policy::TerminalSession);
        let quoted = launch(&[("OV_EDITOR", "'/opt/my editors/vim' -u NONE")]);
        assert_eq!(
            argv(&quoted),
            [
                "/opt/my editors/vim",
                "-u",
                "NONE",
                "+call cursor(12,3)",
                "/work/notes.org"
            ]
        );
        let broken = editor_launch(
            |name| (name == "OV_EDITOR").then(|| "vim 'x".to_owned()),
            Path::new("/work/notes.org"),
            1,
            1,
        );
        assert!(broken.is_err());
    }

    #[test]
    fn editor_defaults_separate_terminal_use_from_waiting() {
        use editor::{default_policy, Policy};
        let words = |args: &[&str]| args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>();
        for (program, arguments, policy) in [
            ("emacsclient", vec!["-n"], Policy::Detached),
            ("emacsclient", vec!["-c"], Policy::BackgroundAwait),
            ("emacsclient", vec!["-n", "-nw"], Policy::TerminalSession),
            ("code", vec![], Policy::Detached),
            ("code", vec!["--wait"], Policy::BackgroundAwait),
            ("gvim", vec!["-f"], Policy::BackgroundAwait),
            ("gvim", vec![], Policy::Detached),
            ("my-editor", vec![], Policy::TerminalSession),
        ] {
            assert_eq!(default_policy(program, &words(&arguments)), policy);
        }
        let code = launch(&[("EDITOR", "code -r")]);
        assert_eq!(
            argv(&code),
            ["code", "-r", "--goto", "/work/notes.org:12:3"]
        );
        assert_eq!(code.policy, Policy::Detached);
    }

    #[cfg(unix)]
    pub(super) mod link_handoff {
        use super::*;
        use crate::worker::{WorkerJob, WorkerPermit};
        use std::{
            fs,
            sync::{
                atomic::{AtomicUsize, Ordering},
                mpsc,
            },
            time::{Duration, Instant},
        };

        static NEXT_FIXTURE: AtomicUsize = AtomicUsize::new(0);

        struct Fixture(PathBuf);

        impl Fixture {
            fn new(name: &str) -> Self {
                let id = NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed);
                let root = std::env::temp_dir().join(format!(
                    "ov-link-handoff-{name}-{}-{id}",
                    std::process::id()
                ));
                fs::create_dir_all(&root).unwrap();
                Self(root)
            }

            fn path(&self, name: &str) -> PathBuf {
                self.0.join(name)
            }

            fn script(&self, name: &str, body: &str) -> PathBuf {
                let path = self.path(name);
                let staging = self.path(&format!("{name}.pending"));
                // A parallel fork can inherit even a CLOEXEC writer until its
                // exec, keeping the script ETXTBSY after fs::write returns.
                // Open the writer only in a child and await its exit: sibling
                // test threads cannot inherit that descriptor. Rename also
                // leaves any readers/writers of a previous publication alone.
                assert!(Command::new("/bin/sh")
                    .args(["-c", "printf '%s' \"$1\" > \"$2\"", "ov-script"])
                    .arg(format!("#!/bin/sh\n{body}\n"))
                    .arg(&staging)
                    .status()
                    .unwrap()
                    .success());
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&staging, fs::Permissions::from_mode(0o700)).unwrap();
                fs::rename(staging, &path).unwrap();
                path
            }
        }

        impl Drop for Fixture {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }

        #[cfg(target_os = "linux")]
        #[test]
        fn script_publication_replaces_an_inode_with_an_inherited_writer() {
            use std::io::{BufRead, BufReader, Write};

            struct Holder(std::process::Child);
            impl Drop for Holder {
                fn drop(&mut self) {
                    let _ = self.0.kill();
                    let _ = self.0.wait();
                }
            }

            let fixture = Fixture::new("script-publication");
            let path = fixture.script("client", "exit 17");
            let writer = fs::OpenOptions::new().write(true).open(&path).unwrap();
            // Extend the parallel fork-to-exec window deterministically: a
            // sibling child retains the parent's writer as stderr until released.
            let mut holder = Holder(
                Command::new("/bin/sh")
                    .args(["-c", "printf 'ready\\n'; read -r release"])
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::from(writer.try_clone().unwrap()))
                    .spawn()
                    .unwrap(),
            );
            let mut ready = String::new();
            BufReader::new(holder.0.stdout.take().unwrap())
                .read_line(&mut ready)
                .unwrap();
            assert_eq!(ready, "ready\n");
            drop(writer);
            // Closing the parent writer is insufficient while its inherited
            // open-file description remains alive in the sibling child.
            assert_eq!(
                Command::new(&path).status().unwrap_err().raw_os_error(),
                Some(libc::ETXTBSY)
            );
            assert_eq!(fixture.script("client", "exit 23"), path);
            assert_eq!(Command::new(&path).status().unwrap().code(), Some(23));
            writeln!(holder.0.stdin.take().unwrap(), "release").unwrap();
            assert!(holder.0.wait().unwrap().success());
        }

        fn wait_for(path: &Path) {
            let due = Instant::now() + Duration::from_secs(5);
            while !path.exists() && Instant::now() < due {
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(path.exists(), "{} was not created", path.display());
        }

        /// A PID is published only when its terminating newline is visible.
        pub(in crate::tui::external) fn wait_for_pid(
            path: &Path,
            deadline: Instant,
            mut pending: impl FnMut(),
        ) -> Result<libc::pid_t, String> {
            loop {
                let contents = match fs::read(path) {
                    Ok(contents) => Some(contents),
                    Err(error) if error.kind() == io::ErrorKind::NotFound => None,
                    Err(error) => return Err(format!("reading {}: {error}", path.display())),
                };
                let diagnostic = |reason: &str| {
                    format!(
                        "{reason}: {} (last contents: {:?})",
                        path.display(),
                        contents.as_deref().map(String::from_utf8_lossy)
                    )
                };
                if let Some(bytes) = contents.as_deref() {
                    if bytes.contains(&b'\n') {
                        let pid = bytes.strip_suffix(b"\n").and_then(|digits| {
                            if digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) {
                                return None;
                            }
                            std::str::from_utf8(digits)
                                .ok()?
                                .parse::<libc::pid_t>()
                                .ok()
                                .filter(|pid| *pid > 0)
                        });
                        return pid.ok_or_else(|| diagnostic("invalid completed PID"));
                    }
                }
                if Instant::now() >= deadline {
                    return Err(diagnostic("timed out waiting for complete PID"));
                }
                pending();
                std::thread::yield_now();
            }
        }

        #[test]
        fn complete_pid_wait_reports_missing_and_incomplete_publication() {
            let fixture = Fixture::new("pid-timeout");
            let path = fixture.path("pid");
            for contents in [None, Some(""), Some("12"), Some("12345")] {
                if let Some(contents) = contents {
                    fs::write(&path, contents).unwrap();
                }
                let error = wait_for_pid(&path, Instant::now(), || {
                    panic!("an expired wait must not remain pending")
                })
                .unwrap_err();
                assert!(error.contains("timed out waiting for complete PID"));
                assert!(error.contains(path.to_str().unwrap()));
                let expected = format!("{:?}", contents);
                assert!(error.contains(&format!("last contents: {expected}")));
            }
        }

        #[test]
        fn complete_pid_wait_rejects_malformed_completed_publication() {
            let fixture = Fixture::new("pid-invalid");
            let path = fixture.path("pid");
            let overflow = format!("{}0\n", libc::pid_t::MAX);
            for contents in [
                b"\n".as_slice(),
                b"0\n",
                b"-1\n",
                b"+1\n",
                b"12x\n",
                b"1\n2\n",
                b"12\ntrailing",
                b"\xff\n",
                overflow.as_bytes(),
            ] {
                fs::write(&path, contents).unwrap();
                let error = wait_for_pid(&path, Instant::now(), || {
                    panic!("completed malformed data must fail immediately")
                })
                .unwrap_err();
                assert!(error.contains("invalid completed PID"));
                assert!(error.contains(path.to_str().unwrap()));
                assert!(error.contains(&format!(
                    "last contents: {:?}",
                    Some(String::from_utf8_lossy(contents))
                )));
            }
        }

        #[test]
        fn complete_pid_wait_holds_empty_and_partial_publications() {
            use std::io::Write;
            let fixture = Fixture::new("pid-publication");
            let path = fixture.path("pid");
            let mut writer = fs::File::create(&path).unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            let remaining = || deadline.saturating_duration_since(Instant::now());
            let (pending_tx, pending_rx) = mpsc::channel();
            let (resume_tx, resume_rx) = mpsc::channel();
            let (result_tx, result_rx) = mpsc::channel();
            std::thread::scope(|scope| {
                let reader_path = path.clone();
                scope.spawn(move || {
                    let result = wait_for_pid(&reader_path, deadline, || {
                        pending_tx.send(()).unwrap();
                        resume_rx
                            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                            .expect("writer releases the next publication stage");
                    });
                    result_tx.send(result).unwrap();
                });
                // Each acknowledgement follows an actual incomplete read. The
                // writer cannot advance until that read has remained pending.
                for fragment in [b"12".as_slice(), b"345".as_slice(), b"\n".as_slice()] {
                    pending_rx
                        .recv_timeout(remaining())
                        .expect("reader remains pending until the newline");
                    assert_eq!(result_rx.try_recv(), Err(mpsc::TryRecvError::Empty));
                    writer.write_all(fragment).unwrap();
                    writer.flush().unwrap();
                    resume_tx.send(()).unwrap();
                }
                assert_eq!(result_rx.recv_timeout(remaining()).unwrap(), Ok(12345));
            });
        }

        #[test]
        fn delayed_emacsclient_waits_off_worker_caller_and_keeps_expression() {
            let fixture = Fixture::new("delayed");
            let args = fixture.path("args");
            let started = fixture.path("started");
            let release = fixture.path("release");
            let script = fixture.script(
                "client",
                &format!(
                    "printf '%s\\n' \"$@\" > {}\n: > {}\nwhile [ ! -e {} ]; do sleep 0.01; done",
                    args.display(),
                    started.display(),
                    release.display()
                ),
            );
            let document = fixture.path("notes.org");
            let program = script.clone();
            let path = document.clone();
            let target = "file:target.org::Heading \"quoted\"\\tail\nnext".to_owned();
            let worker_target = target.clone();
            let job = WorkerJob::spawn("Link handoff", move |permit| {
                follow_link_with_program(permit, &path, &worker_target, program.as_os_str())
                    .map_err(|error| error.to_string())
            });

            wait_for(&started);
            assert!(
                job.poll().is_none(),
                "the emacsclient wait is still pending"
            );
            fs::write(&release, []).unwrap();
            assert_eq!(job.wait_result(), Ok(()));

            let directory = fixture
                .0
                .canonicalize()
                .unwrap()
                .to_string_lossy()
                .into_owned()
                + "/";
            let expression = format!(
                "(progn (require 'org) (let ((default-directory {})) (org-link-open-from-string {})))",
                elisp_string(&directory),
                elisp_string(&format!("[[{target}]]"))
            );
            assert_eq!(
                fs::read_to_string(args).unwrap(),
                format!("-n\n--eval\n{expression}\n")
            );
        }

        #[test]
        fn emacsclient_failure_returns_the_sanitized_short_error() {
            let fixture = Fixture::new("failure");
            let script = fixture.script(
                "client",
                "printf 'server is busy\\nhint: retry later\\n' >&2\nexit 7",
            );
            let permit = WorkerPermit::for_test();
            let error = follow_link_with_program(
                &permit,
                &fixture.path("notes.org"),
                "file:target.org",
                script.as_os_str(),
            )
            .unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::Other);
            assert_eq!(error.to_string(), "server is busy hint: retry later");
        }

        fn await_client_start(
            listener: &std::os::unix::net::UnixListener,
            job: &mut WorkerJob<()>,
            mut pending: impl FnMut(),
        ) -> libc::pid_t {
            use std::io::Read;
            loop {
                match listener.accept() {
                    Ok((mut peer, _)) => {
                        let mut pid = String::new();
                        peer.read_to_string(&mut pid).unwrap();
                        let pid = pid.strip_suffix('\n').expect("complete client PID");
                        assert!(!pid.is_empty() && pid.bytes().all(|byte| byte.is_ascii_digit()));
                        let pid: libc::pid_t = pid.parse().unwrap();
                        assert!(pid > 0);
                        return pid;
                    }
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                    Err(error) => panic!("client startup event: {error}"),
                }
                if let Some(result) = job.poll() {
                    panic!("link worker finished before its startup event: {result:?}");
                }
                pending();
                std::thread::sleep(Duration::from_millis(5));
            }
        }

        #[test]
        fn dropping_link_worker_cancels_and_reaps_the_client() {
            const CASE: &str = "OV_TEST_LINK_CANCELLATION_CLIENT";
            if let Some(socket) = std::env::var_os(CASE) {
                use std::io::Write;
                let socket = PathBuf::from(socket);
                let root = socket.parent().unwrap();
                fs::write(root.join("started"), []).unwrap();
                fs::write(root.join("pid"), format!("{}\n", std::process::id())).unwrap();
                let mut peer = std::os::unix::net::UnixStream::connect(socket).unwrap();
                writeln!(peer, "{}", std::process::id()).unwrap();
                drop(peer);
                // Same long-lived client as the original sleep fixture. The
                // cancellation must kill and reap it before this sleep ends.
                std::thread::sleep(Duration::from_secs(30));
                return;
            }
            let fixture = Fixture::new("cancel");
            let script = fixture.script(
                "client",
                r#"OV_TEST_LINK_CANCELLATION_CLIENT="$0.socket" exec "$0.bin" --exact tui::external::tests::link_handoff::dropping_link_worker_cancels_and_reaps_the_client --nocapture"#,
            );
            std::os::unix::fs::symlink(
                std::env::current_exe().unwrap(),
                fixture.path("client.bin"),
            )
            .unwrap();
            let listener =
                std::os::unix::net::UnixListener::bind(fixture.path("client.socket")).unwrap();
            listener.set_nonblocking(true).unwrap();
            let (result_tx, result_rx) = mpsc::channel();
            // The worker is deliberately not runnable until startup observation
            // is installed. Polling the old marker first deterministically fails.
            let (begin, started) = mpsc::sync_channel::<()>(0);
            let path = fixture.path("notes.org");
            let program = script.clone();
            let mut job = WorkerJob::spawn("Link handoff", move |permit| {
                started.recv().unwrap();
                let result =
                    follow_link_with_program(permit, &path, "file:target.org", program.as_os_str());
                result_tx
                    .send(result.as_ref().copied().map_err(io::Error::kind))
                    .unwrap();
                result.map_err(|error| error.to_string())
            });
            let mut begin = Some(begin);
            // Wait for the actual client or a worker failure, rather than
            // charging scheduler delay against a five-second file poll.
            let pid = await_client_start(&listener, &mut job, || {
                if let Some(begin) = begin.take() {
                    begin.send(()).unwrap();
                }
            });
            drop(job);
            assert_eq!(
                result_rx.recv_timeout(Duration::from_secs(5)).unwrap(),
                Err(io::ErrorKind::Interrupted)
            );
            // The worker publishes its result only after run_bounded has
            // killed and reaped the process group.
            assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
            assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::ESRCH));
        }

        #[test]
        fn link_directory_requires_a_live_permit_and_uses_the_source_parent() {
            let fixture = Fixture::new("directory");
            let permit = WorkerPermit::for_test();
            assert_eq!(
                link_directory(&permit, &fixture.path("notes.org")).unwrap(),
                fixture.0.canonicalize().unwrap()
            );
            assert_eq!(elisp_string("a\"b\\c\n"), "\"a\\\"b\\\\c\\n\"");
        }
    }

    #[derive(Default)]
    struct FakeTty {
        fail_enable: bool,
        fail_disable: bool,
        fail_prepare: bool,
        inline: bool,
        raw: bool,
        enables: usize,
        disables: usize,
        discards: usize,
        prepares: usize,
        restores: usize,
    }

    impl TerminalControl for FakeTty {
        fn enable_raw(&mut self) -> io::Result<()> {
            self.enables += 1;
            if self.fail_enable {
                return Err(io::Error::other("not a tty"));
            }
            self.raw = true;
            Ok(())
        }

        fn disable_raw(&mut self) -> io::Result<()> {
            self.disables += 1;
            if self.fail_disable {
                return Err(io::Error::other("tcsetattr failed"));
            }
            self.raw = false;
            Ok(())
        }

        fn discard_input(&mut self) {
            self.discards += 1;
        }

        fn prepare(&mut self, output: &mut impl Write) -> io::Result<bool> {
            self.prepares += 1;
            if self.fail_prepare {
                output.write_all(b"partial inline reservation")?;
                return Err(io::Error::other("region preparation failed"));
            }
            Ok(!self.inline)
        }

        fn restore(&mut self, output: &mut impl Write) -> io::Result<()> {
            self.restores += 1;
            if self.inline || self.fail_prepare {
                output.write_all(b"restored inline region")?;
            }
            Ok(())
        }
    }

    struct BrokenWriter {
        writes_left: usize,
    }

    impl Write for BrokenWriter {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if self.writes_left == 0 {
                Err(io::Error::other("terminal write failed"))
            } else {
                self.writes_left -= 1;
                Ok(bytes.len())
            }
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn leaving_touches_only_the_modes_that_were_entered() {
        let modes = TerminalModes::new();
        let mut output = Vec::new();
        // Raw mode fails, for example when stdin is not a terminal: nothing
        // was entered, so leaving writes nothing and restores nothing.
        let mut tty = FakeTty {
            fail_enable: true,
            ..FakeTty::default()
        };
        assert!(modes.enter(&mut output, &mut tty).is_err());
        modes.leave(&mut output, &mut tty).unwrap();
        assert!(output.is_empty());
        assert_eq!((tty.disables, tty.discards), (0, 0));

        let mut tty = FakeTty::default();
        modes.enter(&mut output, &mut tty).unwrap();
        let entered = String::from_utf8_lossy(&output).into_owned();
        assert!(entered.contains("\x1b[?1049h"));
        assert!(
            entered.contains("\x1b[?2004h"),
            "enter enables bracketed paste"
        );
        modes.enter(&mut output, &mut tty).unwrap();
        assert_eq!(output.len(), entered.len());
        assert_eq!(tty.enables, 1);

        output.clear();
        modes.leave(&mut output, &mut tty).unwrap();
        let left = String::from_utf8_lossy(&output).into_owned();
        assert!(left.contains("\x1b[?1049l"));
        assert!(
            left.contains("\x1b[?2004l"),
            "leave disables bracketed paste"
        );
        assert!(left.contains("\x1b[?7h"), "leaving restores autowrap");
        assert_eq!(left.matches("\x1b[<1u").count(), 1);
        assert!(!tty.raw);
        // Key releases reported under the popped flags are discarded.
        assert_eq!(tty.discards, 1);
        // A second leave (TerminalGuard after a suspend) must not pop the
        // kitty flags again.
        output.clear();
        modes.leave(&mut output, &mut tty).unwrap();
        assert!(output.is_empty());
        assert_eq!((tty.disables, tty.discards), (1, 1));
        assert_eq!((tty.prepares, tty.restores), (1, 1));

        // A suspend/resume or editor return uses the same paired transition.
        modes.enter(&mut output, &mut tty).unwrap();
        assert!(String::from_utf8_lossy(&output).contains("\x1b[?2004h"));
        output.clear();
        modes.leave(&mut output, &mut tty).unwrap();
        assert!(String::from_utf8_lossy(&output).contains("\x1b[?2004l"));
    }

    #[test]
    fn inline_modes_never_enter_or_leave_the_alternate_screen() {
        let modes = TerminalModes::new();
        let mut output = Vec::new();
        let mut tty = FakeTty {
            inline: true,
            ..FakeTty::default()
        };
        modes.enter(&mut output, &mut tty).unwrap();
        assert!(!String::from_utf8_lossy(&output).contains("\x1b[?1049h"));
        assert!(!modes.alternate.load(Ordering::Acquire));
        assert!(modes.features.load(Ordering::Acquire));
        output.clear();
        modes.leave(&mut output, &mut tty).unwrap();
        let left = String::from_utf8_lossy(&output);
        assert!(!left.contains("\x1b[?1049l"));
        assert!(left.contains("restored inline region"));
        assert_eq!((tty.prepares, tty.restores), (1, 1));
    }

    #[test]
    fn failed_inline_preparation_is_restored_without_unmatched_mode_pops() {
        let modes = TerminalModes::new();
        let mut output = Vec::new();
        let mut tty = FakeTty {
            inline: true,
            fail_prepare: true,
            ..FakeTty::default()
        };
        assert_eq!(
            modes.enter(&mut output, &mut tty).unwrap_err().to_string(),
            "region preparation failed"
        );
        output.clear();
        modes.leave(&mut output, &mut tty).unwrap();
        assert_eq!(output, b"restored inline region");
        assert_eq!((tty.disables, tty.discards), (1, 0));
        assert_eq!((tty.prepares, tty.restores), (1, 1));
    }

    #[test]
    fn a_partial_mode_write_is_cleaned_up_by_the_shared_leave_path() {
        let modes = TerminalModes::new();
        let mut tty = FakeTty::default();
        assert_eq!(
            modes
                .enter(&mut BrokenWriter { writes_left: 1 }, &mut tty)
                .unwrap_err()
                .to_string(),
            "terminal write failed"
        );
        assert!(modes.features.load(Ordering::Acquire));
        let mut cleanup = Vec::new();
        modes.leave(&mut cleanup, &mut tty).unwrap();
        assert!(String::from_utf8_lossy(&cleanup).contains("\x1b[?2004l"));
        assert!(!modes.features.load(Ordering::Acquire));
    }

    #[test]
    fn a_failed_release_takes_the_terminal_back_without_running_the_body() {
        let modes = TerminalModes::new();
        let mut output = Vec::new();
        let mut tty = FakeTty::default();
        modes.enter(&mut output, &mut tty).unwrap();
        output.clear();
        tty.fail_disable = true;
        let mut ran = false;
        let result = modes.released(&mut output, &mut tty, || ran = true);
        assert_eq!(result.unwrap_err().to_string(), "tcsetattr failed");
        assert!(!ran);
        assert_eq!(tty.enables, 2);
        let written = String::from_utf8_lossy(&output).into_owned();
        assert!(written.find("\x1b[?1049l").unwrap() < written.find("\x1b[?1049h").unwrap());
        assert!(written.find("\x1b[?2004l").unwrap() < written.find("\x1b[?2004h").unwrap());
        assert!(modes.raw.load(Ordering::Acquire) && modes.features.load(Ordering::Acquire));

        tty.fail_disable = false;
        let released_start = output.len();
        let value = modes.released(&mut output, &mut tty, || 7);
        assert_eq!(value.unwrap(), 7);
        assert!(tty.raw);
        let transitions = String::from_utf8_lossy(&output[released_start..]);
        assert!(
            transitions.find("\x1b[?2004l").unwrap() < transitions.find("\x1b[?2004h").unwrap()
        );
    }

    #[cfg(unix)]
    #[test]
    fn panic_drops_the_terminal_guard_and_restores_bracketed_paste() {
        const CHILD: &str = "OV_TEST_PANIC_TERMINAL_GUARD";
        if std::env::var_os(CHILD).is_some() {
            let mut output = super::super::presenter::UiOutput::stdout();
            let guard = super::super::presenter::TerminalGuard::new(&output).unwrap();
            MODES.features.store(true, Ordering::Release);
            execute!(&mut output, Print("\x1b[?2004h")).unwrap();
            let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _guard = guard;
                panic!("exercise terminal guard during unwinding");
            }));
            assert!(panic.is_err());
            return;
        }

        use std::{
            fs::File,
            io::Read,
            os::{fd::FromRawFd, unix::process::CommandExt},
            process::Stdio,
        };

        let (mut master_fd, mut slave_fd) = (-1, -1);
        // SAFETY: openpty receives valid output pointers and optional null
        // pointers for the name, termios and window size.
        assert_eq!(
            unsafe {
                libc::openpty(
                    &mut master_fd,
                    &mut slave_fd,
                    std::ptr::null_mut(),
                    std::ptr::null(),
                    std::ptr::null(),
                )
            },
            0
        );
        // SAFETY: openpty returned two owned descriptors above.
        let mut master = unsafe { File::from_raw_fd(master_fd) };
        let slave = unsafe { File::from_raw_fd(slave_fd) };
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "tui::external::tests::panic_drops_the_terminal_guard_and_restores_bracketed_paste",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .env("TERM", "xterm-256color")
            .stdin(Stdio::from(slave.try_clone().unwrap()))
            .stdout(Stdio::from(slave.try_clone().unwrap()))
            .stderr(Stdio::from(slave));
        // SAFETY: pre_exec performs only session/TTY setup before exec, using
        // the child's already duplicated PTY descriptors.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(io::Error::last_os_error());
                }
                if libc::ioctl(0, libc::TIOCSCTTY as libc::c_ulong, 0) == -1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child = command.spawn().unwrap();
        drop(command);
        let status = child.wait().unwrap();

        let mut bytes = Vec::new();
        let mut chunk = [0; 4096];
        loop {
            match master.read(&mut chunk) {
                Ok(0) => break,
                Ok(count) => bytes.extend_from_slice(&chunk[..count]),
                Err(error) if error.raw_os_error() == Some(libc::EIO) => break,
                Err(error) => panic!("could not read terminal guard output: {error}"),
            }
        }
        assert!(
            status.success(),
            "terminal guard child failed: {status}\n{}",
            String::from_utf8_lossy(&bytes)
        );
        let enabled = bytes
            .windows(b"\x1b[?2004h".len())
            .position(|window| window == b"\x1b[?2004h")
            .expect("terminal setup enables bracketed paste");
        let disabled = bytes
            .windows(b"\x1b[?2004l".len())
            .position(|window| window == b"\x1b[?2004l")
            .expect("panic cleanup disables bracketed paste");
        assert!(enabled < disabled, "terminal cleanup follows setup");
    }

    /// The notice queue is process-wide; tests that read it take turns.
    static NOTICE_QUEUE: Mutex<()> = Mutex::new(());

    #[test]
    fn spawned_openers_are_reaped() {
        let _queue = NOTICE_QUEUE.lock().unwrap_or_else(PoisonError::into_inner);
        let mut command = Command::new("sh");
        command.args(["-c", "exit 3"]);
        let mut owner = OpenerRequests::default();
        let id = owner.start("test target".into(), command);
        owner.pending[0].handoff.job.wait_ready();
        let result = owner.collect().pop().unwrap();
        assert_eq!(result.id, id);
        assert_eq!(result.target, "test target");
        assert_eq!(
            result.result,
            Err("Browser opener exited with status 3".into())
        );
        assert!(owner.collect().is_empty());
        owner.start("missing".into(), Command::new("/nonexistent/ov-opener"));
        owner.pending[0].handoff.job.wait_ready();
        assert!(owner.collect()[0].result.is_err());
        crate::worker::WorkerJob::<()>::fail_next_start_for_test();
        owner.start("unscheduled target".into(), Command::new("sh"));
        let failed = owner.collect().pop().unwrap();
        assert_eq!(failed.target, "unscheduled target");
        assert!(failed
            .result
            .unwrap_err()
            .contains("scripted start failure"));
        assert!(owner.collect().is_empty());
        assert_eq!(
            URL_OPENER,
            if cfg!(target_os = "macos") {
                "open"
            } else {
                "xdg-open"
            }
        );
    }
}
