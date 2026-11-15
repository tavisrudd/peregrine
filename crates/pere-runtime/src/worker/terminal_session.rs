//! Exclusive controlling-terminal handoff after the UI releases presentation.
use super::{Ended, OwnedChild, WorkerPermit};
#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
use super::{ExitCleanup, wait_owned_child};
use std::{
    fs::File,
    io,
    os::fd::BorrowedFd,
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicI32, AtomicU8, Ordering},
    },
    time::Duration,
};

#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
use std::{fs::OpenOptions, os::unix::process::CommandExt, process::Stdio, time::Instant};

#[cfg(all(target_os = "wasi", target_vendor = "wasmer"))]
use std::os::fd::AsRawFd;

#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
type TerminalAttributes = rustix::termios::Termios;
#[cfg(all(target_os = "wasi", target_vendor = "wasmer"))]
type TerminalAttributes = libc::termios;

#[cfg(all(
    any(test, feature = "test-support"),
    not(all(target_os = "wasi", target_vendor = "wasmer"))
))]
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
pub struct ReleasedTerminal(Option<Arc<ReturnState>>);

/// The UI retains this acknowledgement independently of a worker's timeout.
/// A synthesized job error never proves foreground ownership was restored.
pub struct TerminalReclaim(Arc<ReturnState>);

impl ReleasedTerminal {
    /// Consume proof that the UI successfully released its active terminal.
    pub fn new(_release: crate::worker::TerminalRelease) -> (Self, TerminalReclaim) {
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
    pub fn restored(&self) -> io::Result<bool> {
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
pub struct TerminalSnapshot {
    tty: File,
    #[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
    foreground: rustix::process::Pid,
    termios: TerminalAttributes,
}

impl TerminalSnapshot {
    pub fn capture(fd: BorrowedFd<'_>) -> io::Result<Self> {
        Self::capture_owned(File::from(fd.try_clone_to_owned()?))
    }

    fn capture_owned(tty: File) -> io::Result<Self> {
        #[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
        let foreground = rustix::termios::tcgetpgrp(&tty)?;
        let termios = read_termios(&tty)?;
        Ok(Self {
            tty,
            #[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
            foreground,
            termios,
        })
    }

    pub fn restore(self) -> io::Result<()> {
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

#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
fn read_termios(tty: &File) -> io::Result<TerminalAttributes> {
    Ok(rustix::termios::tcgetattr(tty)?)
}

#[cfg(all(target_os = "wasi", target_vendor = "wasmer"))]
fn read_termios(tty: &File) -> io::Result<TerminalAttributes> {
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
    if terminal.foreground != rustix::process::getpgrp() {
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
    #[cfg(any(test, feature = "test-support"))]
    if FAIL_HANDOFF.replace(false) {
        return Err(io::Error::from_raw_os_error(libc::EPERM));
    }
    let tty = &session.terminal.as_ref().unwrap().tty;
    #[cfg(any(test, feature = "test-support"))]
    let simulated_short_exit = SHORT_HANDOFF_FAILURE.replace(false);
    #[cfg(any(test, feature = "test-support"))]
    if simulated_short_exit {
        let until = Instant::now() + Duration::from_secs(5);
        while !session.child.as_ref().unwrap().leader_exited() {
            assert!(Instant::now() < until);
            std::thread::sleep(super::CHILD_POLL);
        }
    }
    #[cfg(any(test, feature = "test-support"))]
    let handoff = if simulated_short_exit {
        Err(io::Error::from_raw_os_error(libc::ESRCH))
    } else {
        set_foreground(tty, pid)
    };
    #[cfg(not(any(test, feature = "test-support")))]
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
    if let Some(pid) = rustix::process::Pid::from_raw(pid)
        && let Err(error) = rustix::process::kill_process_group(pid, rustix::process::Signal::CONT)
        && error != rustix::io::Errno::SRCH
    {
        return Err(error.into());
    }
    #[cfg(any(test, feature = "test-support"))]
    if PANIC_AFTER_HANDOFF.replace(false) {
        panic!("test panic after foreground handoff");
    }
    #[cfg(any(test, feature = "test-support"))]
    if PANIC_WHEN_RAW.replace(false) {
        let until = Instant::now() + Duration::from_secs(5);
        while read_termios(tty)?
            .local_modes
            .contains(rustix::termios::LocalModes::ICANON)
        {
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
    let group = rustix::process::Pid::from_raw(group)
        .ok_or_else(|| io::Error::from_raw_os_error(libc::EINVAL))?;
    with_sigttou_blocked(|| set_foreground_unmasked(tty, group))
}
#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
fn set_foreground_unmasked(tty: &File, group: rustix::process::Pid) -> io::Result<()> {
    retry_interrupted(|| rustix::termios::tcsetpgrp(tty, group).map_err(Into::into))
}

#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
fn set_termios_unmasked(tty: &File, attributes: &TerminalAttributes) -> io::Result<()> {
    retry_interrupted(|| {
        rustix::termios::tcsetattr(tty, rustix::termios::OptionalActions::Now, attributes)
            .map_err(Into::into)
    })
}

#[cfg(all(target_os = "wasi", target_vendor = "wasmer"))]
fn set_termios_unmasked(tty: &File, attributes: &TerminalAttributes) -> io::Result<()> {
    retry_interrupted(|| {
        // SAFETY: initialized exact captured attributes and a live terminal fd.
        if unsafe { libc::tcsetattr(tty.as_raw_fd(), libc::TCSANOW, attributes) } == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    })
}

fn retry_interrupted(mut operation: impl FnMut() -> io::Result<()>) -> io::Result<()> {
    loop {
        match operation() {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            result => return result,
        }
    }
}

#[cfg(all(test, not(all(target_os = "wasi", target_vendor = "wasmer"))))]
mod tests;
