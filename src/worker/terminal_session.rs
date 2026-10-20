//! Exclusive controlling-terminal handoff after the UI releases presentation.
#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
use super::{wait_owned_child, ExitCleanup};
use super::{Ended, OwnedChild, WorkerPermit};
use std::{
    fs::File,
    io,
    os::fd::{AsRawFd, BorrowedFd},
    process::Command,
    sync::{
        atomic::{AtomicI32, AtomicU8, Ordering},
        Arc,
    },
    time::Duration,
};

#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
use std::{fs::OpenOptions, os::unix::process::CommandExt, process::Stdio, time::Instant};

#[cfg(all(test, not(all(target_os = "wasi", target_vendor = "wasmer"))))]
thread_local! {
    static PANIC_AFTER_HANDOFF: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static PANIC_WHEN_RAW: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static SHORT_HANDOFF_FAILURE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static FAIL_HANDOFF: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

const PENDING: u8 = 0;
const RESTORED: u8 = 1;
const FAILED: u8 = 2;

struct ReturnState {
    state: AtomicU8,
    error: AtomicI32,
}

/// Move-only authority to borrow the controlling terminal on a worker.
pub(crate) struct ReleasedTerminal(Option<Arc<ReturnState>>);

/// The UI retains this acknowledgement independently of a worker's timeout.
/// A synthesized job error never proves foreground ownership was restored.
pub(crate) struct TerminalReclaim(Arc<ReturnState>);

impl ReleasedTerminal {
    /// # Safety
    /// The sole terminal owner must have successfully left raw/presentation
    /// modes and must stop terminal reads and writes until `restored()` is true.
    /// Only one grant may exist for that release. Minting grants is the audited
    /// UI terminal-release boundary; this function performs no terminal I/O.
    pub(crate) unsafe fn new() -> (Self, TerminalReclaim) {
        let state = Arc::new(ReturnState {
            state: AtomicU8::new(PENDING),
            error: AtomicI32::new(0),
        });
        (Self(Some(Arc::clone(&state))), TerminalReclaim(state))
    }
}

impl Drop for ReleasedTerminal {
    fn drop(&mut self) {
        // A cancelled/unstarted closure never borrowed the foreground group.
        if let Some(state) = self.0.take() {
            state.state.store(RESTORED, Ordering::Release);
        }
    }
}

impl TerminalReclaim {
    pub(crate) fn restored(&self) -> io::Result<bool> {
        match self.0.state.load(Ordering::Acquire) {
            RESTORED => Ok(true),
            FAILED => Err(io::Error::from_raw_os_error(
                self.0.error.load(Ordering::Relaxed),
            )),
            _ => Ok(false),
        }
    }
}

/// Exact terminal state, captured once before startup raw mode for emergency
/// teardown, or after UI release for a normal worker loan. Restoration consumes
/// the snapshot and never waits for child output or process completion.
pub(crate) struct TerminalSnapshot {
    tty: File,
    #[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
    foreground: libc::pid_t,
    termios: libc::termios,
}

impl TerminalSnapshot {
    pub(crate) fn capture(fd: BorrowedFd<'_>) -> io::Result<Self> {
        Self::capture_owned(File::from(fd.try_clone_to_owned()?))
    }

    fn capture_owned(tty: File) -> io::Result<Self> {
        #[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
        let foreground = {
            // SAFETY: this owned descriptor is live and both syscalls initialize
            // local result storage. No terminal settings are changed by capture.
            let foreground = unsafe { libc::tcgetpgrp(tty.as_raw_fd()) };
            if foreground < 0 {
                return Err(io::Error::last_os_error());
            }
            foreground
        };
        let termios = read_termios(&tty)?;
        Ok(Self {
            tty,
            #[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
            foreground,
            termios,
        })
    }

    pub(crate) fn restore(self) -> io::Result<()> {
        #[cfg(all(target_os = "wasi", target_vendor = "wasmer"))]
        {
            set_termios_unmasked(&self.tty, &self.termios)
        }
        #[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
        with_sigttou_blocked(|| {
            let foreground = set_foreground_unmasked(&self.tty, self.foreground);
            // Always attempt exact attributes, even if foreground reclaim failed.
            // TCSANOW does not wait for a potentially wedged output queue.
            let attributes = set_termios_unmasked(&self.tty, &self.termios);
            foreground.and(attributes)
        })
    }
}

fn read_termios(tty: &File) -> io::Result<libc::termios> {
    // SAFETY: tcgetattr initializes local termios storage through a live fd.
    unsafe {
        let mut attributes: libc::termios = std::mem::zeroed();
        if libc::tcgetattr(tty.as_raw_fd(), &mut attributes) < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(attributes)
    }
}

/// Resource drop order is deliberate: reap owned children, reclaim foreground,
/// acknowledge the UI. The guard also runs during a worker panic.
struct Session {
    state: Arc<ReturnState>,
    terminal: Option<TerminalSnapshot>,
    child: Option<OwnedChild>,
    finished: bool,
}

impl Session {
    fn new(mut grant: ReleasedTerminal) -> Self {
        Self {
            state: grant.0.take().expect("terminal grant is consumed once"),
            terminal: None,
            child: None,
            finished: false,
        }
    }

    fn restore(&mut self) -> io::Result<()> {
        if self.finished {
            return Ok(());
        }
        if let Some(child) = &mut self.child {
            child.finish();
        }
        self.child = None;
        let result = self
            .terminal
            .take()
            .map_or(Ok(()), TerminalSnapshot::restore);
        self.finished = true;
        match &result {
            Ok(()) => self.state.state.store(RESTORED, Ordering::Release),
            Err(error) => {
                self.state
                    .error
                    .store(error.raw_os_error().unwrap_or(libc::EIO), Ordering::Relaxed);
                self.state.state.store(FAILED, Ordering::Release);
            }
        }
        result
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.restore();
    }
}

pub(super) fn run(
    permit: &WorkerPermit,
    command: &mut Command,
    grant: ReleasedTerminal,
    limit: Option<Duration>,
) -> io::Result<Ended> {
    let mut session = Session::new(grant);
    let result = execute(permit, command, &mut session, limit);
    // An error restoring the terminal prevents UI resumption even if the child
    // exited successfully. The acknowledgement retains this independently.
    session.restore()?;
    result
}

#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
fn execute(
    permit: &WorkerPermit,
    command: &mut Command,
    session: &mut Session,
    limit: Option<Duration>,
) -> io::Result<Ended> {
    let deadline = match (limit.map(|limit| Instant::now() + limit), permit.deadline()) {
        (Some(left), Some(right)) => Some(left.min(right)),
        (left, right) => left.or(right),
    };
    if permit.cancelled() {
        return Ok(Ended::Cancelled);
    }
    if deadline.is_some_and(|due| Instant::now() >= due) {
        return Ok(Ended::TimedOut);
    }
    let tty = OpenOptions::new().read(true).write(true).open("/dev/tty")?;
    let terminal = TerminalSnapshot::capture_owned(tty)?;
    // The viewer must own its terminal before lending it; never seize a shell's
    // foreground group or silently treat an already-background viewer as owner.
    // SAFETY: getpgrp only inspects this process's current group.
    if terminal.foreground != unsafe { libc::getpgrp() } {
        // A foreign foreground owner is not safe for the UI to resume into.
        // Do not seize its group and do not acknowledge ownership we lack.
        session.state.error.store(libc::EPERM, Ordering::Relaxed);
        session.state.state.store(FAILED, Ordering::Release);
        session.finished = true;
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "viewer does not own the terminal foreground group",
        ));
    }
    session.terminal = Some(terminal);
    // The session's terminal may differ from process stdin/stdout (notably
    // standalone pickers with a machine-output pipe). Never lend those pipes.
    let tty = &session.terminal.as_ref().unwrap().tty;
    command
        .stdin(Stdio::from(tty.try_clone()?))
        .stdout(Stdio::from(tty.try_clone()?))
        .stderr(Stdio::from(tty.try_clone()?))
        .process_group(0);
    // SAFETY: the callback invokes only async-signal-safe POSIX operations on
    // local storage. It cannot stop before exec: spawn waits for its exec pipe.
    unsafe {
        command.pre_exec(|| {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = libc::SIG_DFL;
            libc::sigemptyset(&mut action.sa_mask);
            let mut signals: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut signals);
            for signal in [libc::SIGTTIN, libc::SIGTTOU, libc::SIGTSTP] {
                if libc::sigaction(signal, &action, std::ptr::null_mut()) < 0 {
                    return Err(io::Error::last_os_error());
                }
                libc::sigaddset(&mut signals, signal);
            }
            if libc::sigprocmask(libc::SIG_UNBLOCK, &signals, std::ptr::null_mut()) < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    session.child = Some(OwnedChild::new(command.spawn()?));
    let pid = session.child.as_ref().unwrap().0.as_ref().unwrap().id() as libc::pid_t;
    #[cfg(test)]
    if FAIL_HANDOFF.replace(false) {
        return Err(io::Error::from_raw_os_error(libc::EPERM));
    }
    let tty = &session.terminal.as_ref().unwrap().tty;
    #[cfg(test)]
    let simulated_short_exit = SHORT_HANDOFF_FAILURE.replace(false);
    #[cfg(test)]
    if simulated_short_exit {
        let until = Instant::now() + Duration::from_secs(5);
        while !session.child.as_ref().unwrap().leader_exited() {
            assert!(Instant::now() < until);
            std::thread::sleep(super::CHILD_POLL);
        }
    }
    #[cfg(test)]
    let handoff = if simulated_short_exit {
        Err(io::Error::from_raw_os_error(libc::ESRCH))
    } else {
        set_foreground(tty, pid)
    };
    #[cfg(not(test))]
    let handoff = set_foreground(tty, pid);
    if let Err(error) = handoff {
        // Some systems remove an exited child's empty group before handoff.
        // Only the still-owned, WNOWAIT-confirmed exit authorizes completion;
        // arbitrary ESRCH/EPERM never guesses ownership or retries a new PID.
        if matches!(error.raw_os_error(), Some(libc::ESRCH) | Some(libc::EPERM))
            && session.child.as_ref().unwrap().leader_exited()
        {
            return wait_owned_child(
                session.child.as_mut().unwrap(),
                deadline,
                &permit.control.cancelled,
                ExitCleanup::KillGroup,
                false,
            );
        }
        return Err(error);
    }
    // A program may reach its first tty read before the parent handoff and
    // stop on SIGTTIN. Resume only after it owns the foreground group.
    // SAFETY: this is the unreaped child's own, registered process group.
    if unsafe { libc::kill(-pid, libc::SIGCONT) } < 0 {
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::ESRCH) {
            return Err(error);
        }
    }
    #[cfg(test)]
    if PANIC_AFTER_HANDOFF.replace(false) {
        panic!("test panic after foreground handoff");
    }
    #[cfg(test)]
    if PANIC_WHEN_RAW.replace(false) {
        let until = Instant::now() + Duration::from_secs(5);
        while read_termios(tty)?.c_lflag & libc::ICANON != 0 {
            assert!(Instant::now() < until, "child never entered raw mode");
            std::thread::sleep(super::CHILD_POLL);
        }
        panic!("test panic while child owns raw terminal");
    }
    wait_owned_child(
        session.child.as_mut().unwrap(),
        deadline,
        &permit.control.cancelled,
        ExitCleanup::KillGroup,
        true,
    )
}

#[cfg(all(target_os = "wasi", target_vendor = "wasmer"))]
fn execute(
    _permit: &WorkerPermit,
    _command: &mut Command,
    _session: &mut Session,
    _limit: Option<Duration>,
) -> io::Result<Ended> {
    Err(super::wasix_command::unsupported("terminal editor handoff"))
}

/// POSIX permits background terminal operations when the calling thread
/// blocks SIGTTOU. Keep the old mask even across panic; no global SIG_IGN.
#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
struct SignalMask {
    previous: libc::sigset_t,
    active: bool,
}
#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
impl SignalMask {
    fn block() -> io::Result<Self> {
        // SAFETY: initialized thread-local sigsets; no process-wide disposition.
        unsafe {
            let mut blocked: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut blocked);
            libc::sigaddset(&mut blocked, libc::SIGTTOU);
            let mut previous: libc::sigset_t = std::mem::zeroed();
            let code = libc::pthread_sigmask(libc::SIG_BLOCK, &blocked, &mut previous);
            if code != 0 {
                return Err(io::Error::from_raw_os_error(code));
            }
            Ok(Self {
                previous,
                active: true,
            })
        }
    }
    fn restore(mut self) -> io::Result<()> {
        // SAFETY: restore only this thread's exact saved mask.
        let code = unsafe {
            libc::pthread_sigmask(libc::SIG_SETMASK, &self.previous, std::ptr::null_mut())
        };
        if code != 0 {
            return Err(io::Error::from_raw_os_error(code));
        }
        self.active = false;
        Ok(())
    }
}
#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
impl Drop for SignalMask {
    fn drop(&mut self) {
        if self.active {
            // SAFETY: best-effort restoration during unwind, without panicking.
            unsafe {
                libc::pthread_sigmask(libc::SIG_SETMASK, &self.previous, std::ptr::null_mut());
            }
        }
    }
}
#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
fn with_sigttou_blocked<T>(operation: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
    let mask = SignalMask::block()?;
    let result = operation();
    mask.restore()?;
    result
}
#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
fn set_foreground(tty: &File, group: libc::pid_t) -> io::Result<()> {
    with_sigttou_blocked(|| set_foreground_unmasked(tty, group))
}
#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
fn set_foreground_unmasked(tty: &File, group: libc::pid_t) -> io::Result<()> {
    loop {
        // SAFETY: live controlling-terminal descriptor and owned group ID.
        if unsafe { libc::tcsetpgrp(tty.as_raw_fd(), group) } == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}
fn set_termios_unmasked(tty: &File, attributes: &libc::termios) -> io::Result<()> {
    loop {
        // SAFETY: initialized exact captured attributes, live terminal fd;
        // TCSANOW makes no output-drain wait.
        if unsafe { libc::tcsetattr(tty.as_raw_fd(), libc::TCSANOW, attributes) } == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

#[cfg(all(test, not(all(target_os = "wasi", target_vendor = "wasmer"))))]
mod tests {
    use super::*;
    use crate::worker::{WorkerJob, CHILD_POLL};
    use std::thread;
    use std::{
        io::{Read, Write},
        os::fd::FromRawFd,
    };

    fn sigttou_blocked() -> bool {
        // SAFETY: pthread_sigmask initializes local storage; sigismember reads it.
        unsafe {
            let mut current: libc::sigset_t = std::mem::zeroed();
            assert_eq!(
                libc::pthread_sigmask(libc::SIG_SETMASK, std::ptr::null(), &mut current),
                0
            );
            libc::sigismember(&current, libc::SIGTTOU) == 1
        }
    }

    fn assert_termios_eq(actual: &libc::termios, expected: &libc::termios) {
        assert_eq!(actual.c_iflag, expected.c_iflag);
        assert_eq!(actual.c_oflag, expected.c_oflag);
        assert_eq!(actual.c_cflag, expected.c_cflag);
        assert_eq!(actual.c_lflag, expected.c_lflag);
        assert_eq!(actual.c_cc, expected.c_cc);
        // SAFETY: both references are initialized tcgetattr results.
        unsafe {
            assert_eq!(libc::cfgetispeed(actual), libc::cfgetispeed(expected));
            assert_eq!(libc::cfgetospeed(actual), libc::cfgetospeed(expected));
        }
    }

    /// Runs only in a fresh, single-test process with its own slave PTY.
    #[test]
    fn terminal_fixture() {
        let Some(scenario) = std::env::var_os("OV_WORKER_TERMINAL_FIXTURE") else {
            return;
        };
        // SAFETY: this disposable child owns its process/session; descriptor 0
        // is the fresh slave PTY, never the user's controlling terminal.
        unsafe {
            assert!(libc::setsid() > 0);
            assert_eq!(libc::ioctl(libc::STDIN_FILENO, libc::TIOCSCTTY, 0), 0);
        }
        let tty = File::open("/dev/tty").unwrap();
        let original = read_termios(&tty).unwrap();
        let emergency = if scenario == "emergency" {
            use std::os::fd::AsFd;
            Some(TerminalSnapshot::capture(tty.as_fd()).unwrap())
        } else {
            None
        };
        // The fixture starts with canonical terminal modes and no reader or
        // presenter. This models the UI's successful release boundary.
        let (grant, reclaim) = unsafe { ReleasedTerminal::new() };
        let cancel = scenario == "cancel" || scenario == "raw-cancel";
        let emergency_mode = scenario == "emergency";
        let expected = scenario.clone();
        let mut job = WorkerJob::spawn_service("Terminal fixture child", move |permit| {
            if scenario == "blocked-mask" {
                // SAFETY: only this disposable worker thread's mask changes.
                unsafe {
                    let mut mask: libc::sigset_t = std::mem::zeroed();
                    libc::sigemptyset(&mut mask);
                    libc::sigaddset(&mut mask, libc::SIGTTOU);
                    assert_eq!(
                        libc::pthread_sigmask(libc::SIG_BLOCK, &mask, std::ptr::null_mut()),
                        0
                    );
                }
            }
            let before = sigttou_blocked();
            let mut command = Command::new("/bin/sh");
            command.arg("-c").arg(match scenario.to_str().unwrap() {
                "read" => {
                    "read value; test \"$value\" = hello || exit 7; printf 'CHILD_READ_OK\\n'"
                }
                "short" | "short-handoff-failure" | "blocked-mask" => "printf 'SHORT_CHILD_OK\\n'",
                "stopped" => "kill -STOP $$; printf 'STOPPED_CHILD_RESUMED\\n'",
                "raw-cancel" | "raw-panic" | "emergency" => "stty raw -echo; sleep 30 & wait",
                "raw-crash" => "ulimit -c 0; stty raw -echo; kill -ABRT $$",
                _ => "sleep 30 & wait",
            });
            if scenario == "spawn-failure" {
                command = Command::new("/ov-terminal-fixture-missing-executable");
            }
            PANIC_AFTER_HANDOFF.set(scenario == "panic");
            PANIC_WHEN_RAW.set(scenario == "raw-panic");
            SHORT_HANDOFF_FAILURE.set(scenario == "short-handoff-failure");
            FAIL_HANDOFF.set(scenario == "handoff-failure");
            let limit = (scenario == "deadline").then_some(Duration::from_millis(40));
            let outcome = permit.run_terminal(&mut command, grant, limit);
            assert_eq!(
                sigttou_blocked(),
                before,
                "worker signal mask must be restored"
            );
            Ok(outcome.map_err(|error| error.to_string()))
        });
        if cancel || emergency_mode {
            let until = Instant::now() + Duration::from_secs(5);
            // SAFETY: observing this fixture's live terminal/process group.
            while unsafe { libc::tcgetpgrp(0) == libc::getpgrp() }
                || ((expected == "raw-cancel" || emergency_mode)
                    && read_termios(&tty).unwrap().c_lflag & libc::ICANON != 0)
            {
                assert!(
                    Instant::now() < until,
                    "child never acquired foreground/raw mode"
                );
                thread::sleep(CHILD_POLL);
            }
            if emergency_mode {
                super::super::kill_child_groups();
                // No worker join precedes this emergency restoration.
                emergency.unwrap().restore().unwrap();
                assert_termios_eq(&read_termios(&tty).unwrap(), &original);
                assert_eq!(unsafe { libc::tcgetpgrp(0) }, unsafe { libc::getpgrp() });
            } else {
                job.control.cancel();
            }
        }
        job.wait_ready();
        let result = job.poll().unwrap();
        match expected.to_str().unwrap() {
            "read" | "short" | "short-handoff-failure" | "blocked-mask" | "stopped" => {
                assert!(matches!(result, Ok(Ok(Ended::Exited(status))) if status.success()))
            }
            "cancel" | "raw-cancel" => assert!(matches!(result, Ok(Ok(Ended::Cancelled)))),
            "deadline" => assert!(matches!(result, Ok(Ok(Ended::TimedOut)))),
            "panic" | "raw-panic" => assert!(result.unwrap_err().contains("panicked")),
            "raw-crash" | "emergency" => {
                assert!(matches!(result, Ok(Ok(Ended::Exited(status))) if !status.success()))
            }
            _ => assert!(matches!(result, Ok(Err(_)))),
        }
        assert!(reclaim.restored().unwrap());
        assert_termios_eq(&read_termios(&tty).unwrap(), &original);
        // SAFETY: this disposable process still owns the same controlling PTY.
        assert_eq!(unsafe { libc::tcgetpgrp(0) }, unsafe { libc::getpgrp() });
        println!("TERMINAL_RESTORED_OK");
    }

    #[test]
    fn inherited_terminal_reads_and_cleanup_survive_all_exit_paths() {
        for scenario in [
            "read",
            "short",
            "short-handoff-failure",
            "blocked-mask",
            "stopped",
            "deadline",
            "cancel",
            "raw-cancel",
            "raw-crash",
            "raw-panic",
            "emergency",
            "panic",
            "spawn-failure",
            "handoff-failure",
        ] {
            let mut master = -1;
            let mut slave = -1;
            // SAFETY: openpty initializes the two owned descriptors. No user
            // terminal is involved, and File takes ownership exactly once.
            assert_eq!(
                unsafe {
                    libc::openpty(
                        &mut master,
                        &mut slave,
                        std::ptr::null_mut(),
                        std::ptr::null(),
                        std::ptr::null(),
                    )
                },
                0
            );
            let mut master = unsafe { File::from_raw_fd(master) };
            let slave = unsafe { File::from_raw_fd(slave) };
            // SAFETY: fcntl only changes this fixture's master descriptor.
            unsafe {
                let flags = libc::fcntl(master.as_raw_fd(), libc::F_GETFL);
                assert!(flags >= 0);
                assert_eq!(
                    libc::fcntl(master.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK),
                    0
                );
            }
            let mut command = Command::new(std::env::current_exe().unwrap());
            command
                .args([
                    "--exact",
                    "worker::terminal_session::tests::terminal_fixture",
                    "--nocapture",
                ])
                .env("OV_WORKER_TERMINAL_FIXTURE", scenario)
                .stdin(Stdio::from(slave.try_clone().unwrap()))
                .stdout(Stdio::from(slave.try_clone().unwrap()))
                .stderr(Stdio::from(slave));
            // The fresh test process calls setsid before any terminal work.
            // Its PID becomes its group ID; no caller/user group is signalled.
            let mut child = OwnedChild::new(command.spawn().unwrap());
            master.write_all(b"hello\n").unwrap();
            let until = Instant::now() + Duration::from_secs(8);
            let mut output = Vec::new();
            let mut bytes = [0; 4096];
            loop {
                match master.read(&mut bytes) {
                    Ok(length) => output.extend_from_slice(&bytes[..length]),
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                    Err(error) if error.raw_os_error() == Some(libc::EIO) => {}
                    other => panic!("fixture tty read failed: {other:?}"),
                }
                if child.leader_exited() {
                    break;
                }
                assert!(
                    Instant::now() < until,
                    "{scenario}: {}",
                    String::from_utf8_lossy(&output)
                );
                thread::sleep(CHILD_POLL);
            }
            let status = child.finish().unwrap();
            // Drain bytes emitted immediately before the final exit.
            while let Ok(length) = master.read(&mut bytes) {
                if length == 0 {
                    break;
                }
                output.extend_from_slice(&bytes[..length]);
            }
            let output = String::from_utf8_lossy(&output);
            assert!(status.success(), "{scenario}: {output}");
            assert!(
                output.contains("TERMINAL_RESTORED_OK"),
                "{scenario}: {output}"
            );
            if scenario == "read" {
                assert!(output.contains("CHILD_READ_OK"));
            }
        }
    }

    #[test]
    fn an_unstarted_grant_acknowledges_without_touching_terminal_state() {
        // Construct the private state directly: this test needs no terminal
        // ownership assertion because no actual terminal is borrowed.
        let state = Arc::new(ReturnState {
            state: AtomicU8::new(PENDING),
            error: AtomicI32::new(0),
        });
        let reclaim = TerminalReclaim(Arc::clone(&state));
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..1024 {
                assert!(!reclaim.restored().unwrap());
            }
        });
        assert_eq!(allocations, 0);
        drop(ReleasedTerminal(Some(state)));
        assert!(reclaim.restored().unwrap());
    }
}
