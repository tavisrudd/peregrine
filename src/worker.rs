//! Shared cancellable background work and bounded child processes.

use std::{
    io::{self, Read, Write},
    marker::PhantomData,
    panic::{catch_unwind, AssertUnwindSafe},
    process::{Command, ExitStatus, Stdio},
    rc::Rc,
    sync::{
        atomic::{fence, AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError},
        Arc, Mutex, PoisonError,
    },
    thread,
    time::{Duration, Instant},
};

#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
use std::{os::unix::process::CommandExt, process::Child};

#[cfg(all(target_os = "wasi", target_vendor = "wasmer"))]
mod wasix_child;
#[cfg(any(all(target_os = "wasi", target_vendor = "wasmer"), test))]
mod wasix_command;
#[cfg(all(target_os = "wasi", target_vendor = "wasmer"))]
use wasix_child::OwnedChild;

mod affinity;
pub(crate) use affinity::{CpuMask, UiAffinity};

/// Startup-only capture of the independently opt-in pool placement policy.
pub(crate) fn capture_pool_affinity(enabled: bool) {
    affinity::capture_pool(enabled);
}
mod ui_channel;
pub(crate) use ui_channel::{ui_channel, ui_sync_channel, UiReceiver, UiSender};

mod pool;
#[cfg(all(test, target_os = "linux", target_arch = "x86_64"))]
pub(crate) use pool::hop_access as hop_pool;
mod terminal_session;
use pool::Lane;
pub(crate) use pool::{current_thread_name, prewarm};
pub(crate) use terminal_session::{ReleasedTerminal, TerminalReclaim, TerminalSnapshot};

/// How long a job may run before its permit reports the deadline.
pub(crate) const OPEN_DEADLINE: Duration = Duration::from_secs(15);
/// How long after a job's deadline the UI keeps waiting, so a worker that
/// stops at its deadline can still hand back what it has.
const DEADLINE_GRACE: Duration = Duration::from_secs(1);
/// How often a running child process is checked for exit, cancellation and
/// its deadline.
const CHILD_POLL: Duration = Duration::from_millis(5);
/// How long to wait for a child's pipes to close after it exits or is
/// killed. A grandchild that inherited a pipe cannot hold the worker longer.
const PIPE_GRACE: Duration = Duration::from_millis(200);

static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);

/// State a job handle shares with its worker: the cancellation token, the
/// job's generation and its deadline.
struct JobControl {
    cancelled: AtomicBool,
    result_ready: AtomicBool,
    producer_ended: AtomicBool,
    generation: u64,
    deadline: Option<Instant>,
    initiating_context: Option<crate::event_trace::Context>,
}

impl JobControl {
    fn new(limit: Duration) -> Arc<Self> {
        Arc::new(Self {
            cancelled: AtomicBool::new(false),
            result_ready: AtomicBool::new(false),
            producer_ended: AtomicBool::new(false),
            generation: NEXT_GENERATION.fetch_add(1, Ordering::Relaxed),
            deadline: Some(Instant::now() + limit),
            initiating_context: crate::event_trace::current(),
        })
    }

    fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

/// A disconnected producer must remain observable even if setup or tracing
/// unwinds before ordinary publication. Successful results already notify.
struct ResultEnd {
    control: Arc<JobControl>,
    notify: Option<fn()>,
}
impl Drop for ResultEnd {
    fn drop(&mut self) {
        self.control.producer_ended.store(true, Ordering::Release);
        if !self.control.result_ready.load(Ordering::Acquire)
            && !self.control.cancelled.load(Ordering::Relaxed)
        {
            if let Some(notify) = self.notify {
                notify();
            }
        }
    }
}

thread_local! {
    /// The job the current worker thread is running, so child processes
    /// started deep inside it (`git show` and `delta` behind a source view,
    /// for example) obey its cancellation and deadline without a permit
    /// being passed down to them.
    static CURRENT_JOB: std::cell::RefCell<Option<Arc<JobControl>>> =
        const { std::cell::RefCell::new(None) };
}

/// Runs `work` with `control` as the thread's current job.
fn with_job<T>(control: &Arc<JobControl>, work: impl FnOnce() -> T) -> T {
    let previous = CURRENT_JOB.with(|job| job.replace(Some(Arc::clone(control))));
    let result = work();
    CURRENT_JOB.with(|job| *job.borrow_mut() = previous);
    result
}

/// Causal handoff and session notification transport. Suppression is explicit.
#[derive(Clone)]
struct TraceCapture {
    notification: crate::wake::NotificationContext,
    context: Option<crate::event_trace::Context>,
    command: Option<crate::event_trace::CommandIdentity>,
    suppressed: bool,
}
impl TraceCapture {
    fn capture() -> Self {
        Self {
            notification: crate::wake::NotificationContext::capture(),
            context: crate::event_trace::current(),
            command: crate::event_trace::current_command(),
            suppressed: crate::event_trace::is_suppressed(),
        }
    }
    fn install(self, task: bool, label: &'static str) -> WorkerTrace {
        let suppression = self.suppressed.then(crate::event_trace::suppress);
        let context = self.context.map(crate::event_trace::context_guard);
        let command = crate::event_trace::command_guard(self.command);
        let span = if task {
            self.context.map(|context| {
                let span = crate::event_trace::SpanGuard::new(
                    context,
                    crate::event_trace::Phase::WorkerTask,
                );
                crate::event_trace::attribute(
                    "ov.task.name",
                    crate::event_trace::AttributeValue::Text(label),
                );
                span
            })
        } else {
            None
        };
        WorkerTrace {
            _notification: self.notification.install(),
            span,
            _task_context: task.then(|| crate::wake::task_context(label)),
            _command: command,
            _context: context,
            _suppression: suppression,
        }
    }
}
/// Drop the task span before restoring its context and suppression state.
struct WorkerTrace {
    _notification: crate::wake::NotificationScope,
    span: Option<crate::event_trace::SpanGuard>,
    _task_context: Option<crate::wake::TaskContext>,
    _command: crate::event_trace::CommandGuard,
    _context: Option<crate::event_trace::ContextGuard>,
    _suppression: Option<crate::event_trace::SuppressionGuard>,
}
impl WorkerTrace {
    fn result<T>(&mut self, result: &Result<T, String>) {
        if let Some(span) = &mut self.span {
            span.set_status(if result.is_ok() {
                crate::event_trace::Status::Ok
            } else {
                crate::event_trace::Status::Error
            });
        }
        // Complete task evidence before result delivery can wake its owner.
        // Keep the causal scope installed while publishing and flushing it.
        drop(self.span.take());
    }
}

/// Only worker closures receive this capability. Blocking loaders can require
/// it, so the event loop cannot call them by accident. It also carries the
/// job's cancellation token and deadline, which child processes started
/// through it obey. The capability is local to the worker thread: neither an
/// owned permit nor its reference can travel in a Send closure or job result.
pub(crate) struct WorkerPermit {
    control: Arc<JobControl>,
    _thread: PhantomData<Rc<()>>,
}

impl WorkerPermit {
    fn from_control(control: Arc<JobControl>) -> Self {
        Self {
            control,
            _thread: PhantomData,
        }
    }

    pub(crate) fn current() -> Option<Self> {
        CURRENT_JOB.with(|job| {
            job.borrow()
                .as_ref()
                .map(|control| Self::from_control(Arc::clone(control)))
        })
    }
    #[cfg(test)]
    pub(crate) fn for_test() -> Self {
        Self::from_control(JobControl::new(OPEN_DEADLINE))
    }

    /// Whether the job's handle was dropped or cancelled.
    pub(crate) fn cancelled(&self) -> bool {
        self.control.cancelled.load(Ordering::Relaxed)
    }

    pub(crate) fn deadline(&self) -> Option<Instant> {
        self.control.deadline
    }

    /// The error a worker returns when it stops early, or `Ok` to go on.
    pub(crate) fn check(&self) -> Result<(), String> {
        if self.cancelled() {
            Err("cancelled".to_owned())
        } else if self
            .control
            .deadline
            .is_some_and(|due| Instant::now() >= due)
        {
            Err("timed out".to_owned())
        } else {
            Ok(())
        }
    }

    /// Measure a named child task on this worker, retaining its causal parent.
    /// This schedules no work and restores the calling context on every exit.
    pub(crate) fn trace_task<T>(
        &self,
        label: &'static str,
        work: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        self.check()?;
        let mut scope = TraceCapture::capture().install(true, label);
        let result = work();
        scope.result(&result);
        result
    }

    /// Measure one step within this worker without claiming another worker task.
    /// Stage spans preserve nesting and remain visible in detailed phase reports.
    pub(crate) fn trace_stage<T>(
        &self,
        label: &'static str,
        work: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        self.check()?;
        let mut stage = crate::event_trace::stage(label);
        let result = work();
        if let Some(stage) = &mut stage {
            stage.set_status(if result.is_ok() {
                crate::event_trace::Status::Ok
            } else {
                crate::event_trace::Status::Error
            });
        }
        result
    }

    /// Runs `command` to completion, or until `limit`, the job's deadline or
    /// its cancellation, whichever comes first. The child is killed and
    /// reaped in every case.
    pub(crate) fn run(
        &self,
        command: &mut Command,
        limit: Duration,
        max_stdout: usize,
    ) -> io::Result<ProcessOutput> {
        self.run_bounded(command, limit, max_stdout, DIAGNOSTIC_BYTES)
    }

    /// Like `run`, with explicit stdout and diagnostic stderr budgets. Stdout
    /// overflow is an error, including during exit drain. Stderr is an excerpt;
    /// excess diagnostics are discarded and marked without changing exit status.
    pub(crate) fn run_bounded(
        &self,
        command: &mut Command,
        limit: Duration,
        max_stdout: usize,
        max_stderr: usize,
    ) -> io::Result<ProcessOutput> {
        let deadline = self.control.deadline.map_or_else(
            || Instant::now() + limit,
            |due| (Instant::now() + limit).min(due),
        );
        run_command_with_policy(
            command,
            None,
            Some(deadline),
            Some(&self.control.cancelled),
            |_| true,
            CapturePolicy::stdout(max_stdout).stderr(max_stderr),
        )
    }

    /// Await a bounded-output program for the owner's lifetime. Persistent
    /// jobs have cancellation but no arbitrary human interaction timeout.
    pub(crate) fn run_awaiting(
        &self,
        command: &mut Command,
        max_stdout: usize,
        max_stderr: usize,
    ) -> io::Result<ProcessOutput> {
        run_command_with_policy(
            command,
            None,
            self.deadline(),
            Some(&self.control.cancelled),
            |_| true,
            CapturePolicy::stdout(max_stdout).stderr(max_stderr),
        )
    }

    /// The caller has relinquished terminal input and presentation. This
    /// worker owns the child and foreground group until reclaim acknowledgement.
    /// Child stdio uses the controlling terminal, preserving redirected CLI pipes.
    pub(crate) fn run_terminal(
        &self,
        command: &mut Command,
        terminal: ReleasedTerminal,
        limit: Option<Duration>,
    ) -> io::Result<Ended> {
        terminal_session::run(self, command, terminal, limit)
    }

    /// A successful launcher hands its surviving descendants to the caller's
    /// declared detached policy. Cancellation/failure still owns group cleanup.
    pub(crate) fn run_detached(&self, command: &mut Command, limit: Duration) -> io::Result<Ended> {
        #[cfg(all(target_os = "wasi", target_vendor = "wasmer"))]
        {
            let _ = (command, limit);
            Err(wasix_command::unsupported("detached external programs"))
        }
        #[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
        {
            let requested = Instant::now() + limit;
            let deadline = self.deadline().map_or(requested, |due| due.min(requested));
            if self.cancelled() {
                return Ok(Ended::Cancelled);
            }
            command
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .process_group(0);
            let mut child = OwnedChild::new(command.spawn()?);
            wait_owned_child(
                &mut child,
                Some(deadline),
                &self.control.cancelled,
                ExitCleanup::DetachSuccessful,
                false,
            )
        }
    }

    /// Like [`WorkerPermit::run`], passing each chunk of standard output to
    /// `on_output` as it arrives, without retaining a second stdout copy.
    /// `ProcessOutput::stdout` is empty. The child stops when the callback
    /// returns false; the callback owns its own accumulation or parsing limits.
    pub(crate) fn run_streaming(
        &self,
        command: &mut Command,
        limit: Duration,
        on_output: impl FnMut(&[u8]) -> bool,
    ) -> io::Result<ProcessOutput> {
        let deadline = self.control.deadline.map_or_else(
            || Instant::now() + limit,
            |due| (Instant::now() + limit).min(due),
        );
        run_command(
            command,
            None,
            deadline,
            Some(&self.control.cancelled),
            CapturePolicy::streaming(),
            on_output,
        )
    }
}

/// How a child process run by [`run_command`] ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Ended {
    Exited(ExitStatus),
    /// Killed at its deadline; the output is what it wrote until then.
    TimedOut,
    /// Killed because its job was cancelled.
    Cancelled,
    /// Killed because the output callback asked it to stop.
    Stopped,
}

/// Default diagnostic prefix budget; the truncation marker is additional.
const DIAGNOSTIC_BYTES: usize = 16 * 1024;

/// Capture belongs to the shared runner; callers choose their data budget.
/// Callback-only stdout is delivered without a second retained copy or total cap.
#[derive(Clone, Copy)]
pub(crate) struct CapturePolicy {
    stdout: Option<usize>,
    stderr: usize,
}

impl CapturePolicy {
    pub(crate) const fn stdout(maximum: usize) -> Self {
        Self {
            stdout: Some(maximum),
            stderr: DIAGNOSTIC_BYTES,
        }
    }

    pub(crate) const fn streaming() -> Self {
        Self {
            stdout: None,
            stderr: DIAGNOSTIC_BYTES,
        }
    }

    pub(crate) const fn stderr(mut self, maximum: usize) -> Self {
        self.stderr = maximum;
        self
    }
}

pub(crate) struct ProcessOutput {
    pub(crate) ended: Ended,
    pub(crate) stdout: Vec<u8>,
    pub(crate) stderr: Vec<u8>,
}

/// A capture failure is different from an optional program being unavailable.
#[derive(Debug)]
enum CaptureError {
    StdoutOverflow(usize),
    IncompleteStdout,
}
impl std::fmt::Display for CaptureError {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::StdoutOverflow(maximum) => {
                write!(out, "stdout exceeded capture limit of {maximum} bytes")
            }
            Self::IncompleteStdout => out.write_str("stdout capture incomplete after child exit"),
        }
    }
}
impl std::error::Error for CaptureError {}

impl ProcessOutput {
    /// Optional probes may omit unavailable programs and unsuccessful exits,
    /// but must propagate capture failures through their existing error owner.
    pub(crate) fn optional(result: io::Result<Self>) -> io::Result<Option<Self>> {
        match result {
            Ok(output) => Ok(output.success().then_some(output)),
            Err(error)
                if error
                    .get_ref()
                    .is_some_and(|inner| inner.is::<CaptureError>()) =>
            {
                Err(error)
            }
            Err(_) => Ok(None),
        }
    }

    pub(crate) fn code(&self) -> Option<i32> {
        match self.ended {
            Ended::Exited(status) => status.code(),
            _ => None,
        }
    }

    /// Killed at its deadline.
    pub(crate) fn timed_out(&self) -> bool {
        self.ended == Ended::TimedOut
    }

    pub(crate) fn success(&self) -> bool {
        matches!(self.ended, Ended::Exited(status) if status.success())
    }
}

/// A child process leading its own process group. The leader is reaped only
/// in [`OwnedChild::finish`], after the group is killed, so the group ID
/// stays reserved (by the leader or its zombie) for as long as it may be
/// signalled. Dropping it finishes it, so no path out of a worker leaves the
/// child or anything it started running.
#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
struct OwnedChild(Option<Child>);

/// Native process group IDs, or WASIX single-child IDs, that remain owned.
/// The session can kill them when it ends while workers still run.
static LIVE_GROUPS: Mutex<Vec<i32>> = Mutex::new(Vec::new());

fn live_groups() -> std::sync::MutexGuard<'static, Vec<i32>> {
    LIVE_GROUPS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Kills every owned native group or WASIX child still running. The
/// interactive session calls it when it ends, normally or by a panic, since
/// workers may still be waiting on children that would outlive the viewer.
pub(crate) fn kill_child_groups() {
    for &group in live_groups().iter() {
        // SAFETY: `kill` has no memory-safety preconditions. Native leaders
        // remain unreaped while registered. WASIX try_wait removes the PID
        // under this lock when reaping, so neither ID can have been reused.
        unsafe {
            #[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
            let target = -group;
            #[cfg(all(target_os = "wasi", target_vendor = "wasmer"))]
            let target = group;
            libc::kill(target, libc::SIGKILL);
        }
    }
}

#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
impl OwnedChild {
    fn new(child: Child) -> Self {
        if let Ok(pid) = i32::try_from(child.id()) {
            live_groups().push(pid);
        }
        Self(Some(child))
    }

    /// Whether the leader has exited, leaving it unreaped (`WNOWAIT`).
    fn leader_exited(&self) -> bool {
        let Some(child) = &self.0 else {
            return true;
        };
        // SAFETY: `waitid` writes only into `info`, a zeroed plain C struct.
        unsafe {
            let mut info: libc::siginfo_t = std::mem::zeroed();
            libc::waitid(
                libc::P_PID,
                child.id() as libc::id_t,
                &mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            ) == 0
                && info.si_pid() != 0
        }
    }

    fn leader_succeeded(&self) -> bool {
        let Some(child) = &self.0 else {
            return false;
        };
        // SAFETY: local siginfo storage and this owned, unreaped child.
        unsafe {
            let mut info: libc::siginfo_t = std::mem::zeroed();
            libc::waitid(
                libc::P_PID,
                child.id() as libc::id_t,
                &mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            ) == 0
                && info.si_pid() != 0
                && info.si_code == libc::CLD_EXITED
                && info.si_status() == 0
        }
    }

    /// Release a successfully exited detached launcher while leaving its
    /// surviving descendants running. Never release a still-running leader.
    fn release_after_exit(&mut self) -> Option<ExitStatus> {
        if !self.leader_exited() {
            return None;
        }
        let mut child = self.0.take()?;
        if let Ok(pid) = i32::try_from(child.id()) {
            live_groups().retain(|group| *group != pid);
        }
        child.wait().ok()
    }

    fn continue_if_stopped(&self) -> io::Result<()> {
        let Some(child) = &self.0 else {
            return Ok(());
        };
        // SAFETY: this owns the unreaped leader. WSTOPPED consumes only stop
        // notifications, never the exit status reserving the process group ID.
        unsafe {
            let mut info: libc::siginfo_t = std::mem::zeroed();
            if libc::waitid(
                libc::P_PID,
                child.id() as libc::id_t,
                &mut info,
                libc::WSTOPPED | libc::WNOHANG,
            ) < 0
            {
                let error = io::Error::last_os_error();
                if error.kind() != io::ErrorKind::Interrupted {
                    return Err(error);
                }
            } else if info.si_pid() != 0
                && libc::kill(-(child.id() as libc::pid_t), libc::SIGCONT) < 0
            {
                let error = io::Error::last_os_error();
                if error.raw_os_error() != Some(libc::ESRCH) {
                    return Err(error);
                }
            }
        }
        Ok(())
    }

    /// Kills whatever is left of the group, the leader included, then reaps
    /// the leader and returns its exit status. Processes the child left in
    /// the background die with it, so none can keep an output pipe open.
    fn finish(&mut self) -> Option<ExitStatus> {
        let mut child = self.0.take()?;
        if let Ok(pid) = i32::try_from(child.id()) {
            let mut groups = live_groups();
            groups.retain(|group| *group != pid);
            // SAFETY: `kill` has no memory-safety preconditions. The leader
            // is not reaped yet, so the group ID cannot have been reused.
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
            }
        }
        child.wait().ok()
    }
}

#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
enum ExitCleanup {
    KillGroup,
    DetachSuccessful,
}

/// Shared non-piped process wait. Only worker capabilities call this; terminal
/// programs retain foreground ownership while a stopped group is continued.
#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
fn wait_owned_child(
    child: &mut OwnedChild,
    deadline: Option<Instant>,
    cancelled: &AtomicBool,
    cleanup: ExitCleanup,
    continue_stopped: bool,
) -> io::Result<Ended> {
    loop {
        if child.leader_exited() {
            // Unsuccessful launchers do not acquire the detached exemption.
            // Inspect WNOWAIT before deciding whether descendants may survive.
            let detach =
                matches!(cleanup, ExitCleanup::DetachSuccessful) && child.leader_succeeded();
            let status = if detach {
                child.release_after_exit()
            } else {
                child.finish()
            };
            return status
                .map(Ended::Exited)
                .ok_or_else(|| io::Error::other("lost the child"));
        }
        if deadline.is_some_and(|due| Instant::now() >= due) {
            return Ok(Ended::TimedOut);
        }
        if cancelled.load(Ordering::Relaxed) {
            return Ok(Ended::Cancelled);
        }
        if continue_stopped {
            child.continue_if_stopped()?;
        }
        thread::sleep(CHILD_POLL);
    }
}

#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
impl Drop for OwnedChild {
    fn drop(&mut self) {
        self.finish();
    }
}

/// A long-lived child process, such as a language server, that a session
/// keeps across jobs. It leads its own process group, registered like a
/// job's children, so [`kill_child_groups`] ends it with the session;
/// dropping it kills the group and reaps the leader.
pub(crate) struct ServiceChild {
    /// Held for its drop, which kills the group.
    _child: OwnedChild,
}

impl ServiceChild {
    /// Starts `command` with piped standard input and output and discarded
    /// standard error, returning the child and its two pipes.
    pub(crate) fn spawn(
        command: &mut Command,
    ) -> io::Result<(Self, std::process::ChildStdin, std::process::ChildStdout)> {
        #[cfg(all(target_os = "wasi", target_vendor = "wasmer"))]
        {
            let _ = command;
            Err(wasix_command::unsupported("persistent external services"))
        }
        #[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
        {
            command
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .process_group(0);
            let mut child = OwnedChild::new(command.spawn()?);
            let spawned = child.0.as_mut().expect("child was just spawned");
            let (Some(stdin), Some(stdout)) = (spawned.stdin.take(), spawned.stdout.take()) else {
                return Err(io::Error::other("child pipes were not created"));
            };
            Ok((Self { _child: child }, stdin, stdout))
        }
    }
}

/// Thread names are `ov-` and the label in kebab case, so a panic report or
/// `top -H` names the job.
pub(crate) fn thread_name(label: &str) -> String {
    let mut name = String::with_capacity(label.len() + 3);
    normalized_thread_name(label, |byte| name.push(byte as char));
    name
}

/// Emits the shared normalized name without requiring an owned result.
fn normalized_thread_name(label: &str, mut emit: impl FnMut(u8)) {
    emit(b'o');
    emit(b'v');
    emit(b'-');
    let mut previous_hyphen = true;
    for ch in label.chars() {
        if ch.is_ascii_alphanumeric() {
            emit(ch.to_ascii_lowercase() as u8);
            previous_hyphen = false;
        } else if !previous_hyphen {
            emit(b'-');
            previous_hyphen = true;
        }
    }
}

/// Writes the OS-bounded prefix of a normalized thread name into caller storage.
pub(crate) fn thread_name_prefix(label: &str, output: &mut [u8]) -> usize {
    let mut length = 0;
    normalized_thread_name(label, |byte| {
        if length < output.len() {
            output[length] = byte;
            length += 1;
        }
    });
    length
}

/// Runs finite detached `work` on a pool thread, which carries the name
/// `name` (`ov-…`) while it runs. Every thread the viewer starts has a name,
/// so panic reports and `top -H` identify it. Work with a result or a
/// cancellation token uses [`WorkerJob`] instead.
pub(crate) fn spawn_named(name: &'static str, work: impl FnOnce() + Send + 'static) {
    try_spawn_named(name, work)
        .unwrap_or_else(|error| panic!("could not start thread {name}: {error}"));
}

/// [`spawn_named`] for a caller that falls back when no thread can start;
/// `work` is then dropped unrun.
pub(crate) fn try_spawn_named(
    name: &'static str,
    work: impl FnOnce() + Send + 'static,
) -> io::Result<()> {
    submit_named(Lane::Normal, name, work)
}

fn submit_named(
    lane: Lane,
    name: &'static str,
    work: impl FnOnce() + Send + 'static,
) -> io::Result<()> {
    let notification = crate::wake::NotificationContext::capture();
    pool::submit(
        lane,
        Box::new(move || {
            let _notification = notification.install();
            let _name = pool::job_name(pool::JobTag::Thread(name));
            work();
        }),
    )
}

/// Restore the placement inherited by the UI before it narrowed its mask.
pub(crate) fn restore_startup_affinity() {
    if let Some(startup) = pool::startup_affinity() {
        startup.restore();
    }
}

/// Register only the raw placement syscall in the child, keeping the parent
/// UI mask unchanged and avoiding allocation or locks between fork and exec.
pub(crate) fn restore_child_affinity(command: &mut Command) {
    #[cfg(target_os = "linux")]
    if let Some(startup) = pool::startup_affinity() {
        use std::os::unix::process::CommandExt;
        let mask = startup.mask.clone();
        // SAFETY: the hook only fills a stack bitmask and calls the affinity
        // syscall. It does not allocate, acquire locks or invoke callbacks.
        unsafe {
            command.pre_exec(move || {
                let _ = mask.set();
                Ok(())
            });
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = command;
}

/// Starts a thread of its own named `name` (`ov-…`), for work that lives as
/// long as something the session keeps, such as the reader of a language
/// server connection. A pool thread would stay taken for that whole time.
pub(crate) fn spawn_dedicated(name: &str, work: impl FnOnce() + Send + 'static) {
    let notification = crate::wake::NotificationContext::capture();
    thread::Builder::new()
        .name(name.to_owned())
        .spawn(move || {
            restore_startup_affinity();
            let _notification = notification.install();
            work();
        })
        .unwrap_or_else(|error| panic!("could not start thread {name}: {error}"));
}

#[derive(Default)]
struct PipeState {
    exceeded: AtomicBool,
    failed: AtomicBool,
    stop: AtomicBool,
}

// Stop discard-only readers too. Dropping receivers releases blocked sends;
// killing the owned child group closes reads from ordinary descendants.
struct StopReaders([Arc<PipeState>; 2]);
impl Drop for StopReaders {
    fn drop(&mut self) {
        for state in &self.0 {
            state.stop.store(true, Ordering::Relaxed);
        }
    }
}

/// Reads `pipe` to its end on an I/O-lane pool thread named `name`. The reader ends at
/// end of file, which the run's process-group kill brings at once, or when
/// the run stops collecting.
fn spawn_pipe_reader(
    name: &'static str,
    mut pipe: impl Read + Send + 'static,
    maximum: Option<usize>,
    state: Arc<PipeState>,
    excerpt: bool,
) -> io::Result<Receiver<Vec<u8>>> {
    // Bound queued chunk metadata as well as bytes. The process loop collects
    // both pipes concurrently, so stderr cannot deadlock a productive child.
    let (send, receive) = mpsc::sync_channel(4);
    submit_named(Lane::Io, name, move || {
        let mut buffer = vec![0; 64 * 1024];
        let mut remaining = maximum;
        while !state.stop.load(Ordering::Relaxed) {
            match pipe.read(&mut buffer) {
                Ok(0) => break,
                Ok(read) => {
                    let retained = remaining.map_or(read, |left| left.min(read));
                    if retained < read {
                        state.exceeded.store(true, Ordering::Relaxed);
                    }
                    if retained != 0 && send.send(buffer[..retained].to_vec()).is_err() {
                        break;
                    }
                    if let Some(left) = &mut remaining {
                        *left -= retained;
                    }
                    if retained < read && !excerpt {
                        break;
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => {
                    state.failed.store(true, Ordering::Relaxed);
                    break;
                }
            }
        }
    })?;
    Ok(receive)
}

/// Collects what a pipe reader still has, waiting at most until `until`.
fn drain_pipe(
    receive: &Receiver<Vec<u8>>,
    into: &mut Vec<u8>,
    until: Instant,
    maximum: Option<usize>,
) -> bool {
    loop {
        if Instant::now() >= until {
            return false;
        }
        match receive.recv_timeout(until.saturating_duration_since(Instant::now())) {
            Ok(chunk) => append_output(into, &chunk, maximum),
            Err(RecvTimeoutError::Disconnected) => return true,
            Err(RecvTimeoutError::Timeout) => return false,
        }
    }
}

fn append_output(into: &mut Vec<u8>, chunk: &[u8], maximum: Option<usize>) {
    if let Some(maximum) = maximum {
        if into.capacity() - into.len() < chunk.len() {
            let needed = into.len() + chunk.len();
            let capacity = needed.max(into.capacity().saturating_mul(2)).min(maximum);
            into.reserve_exact(capacity - into.len());
        }
    }
    into.extend_from_slice(chunk);
}

/// Runs `command` with piped output and enforces `deadline` and `cancel`
/// in-process. Native children own groups; WASIX admits only packaged rg
/// without subprocess integrations, and owns that one process.
/// `input`, when given, is written to the child's standard input from a
/// separate thread, so a child that fills its output pipe cannot deadlock.
/// Output written before a deadline or cancellation is kept.
pub(crate) fn run_command(
    command: &mut Command,
    input: Option<Arc<Vec<u8>>>,
    deadline: Instant,
    cancel: Option<&AtomicBool>,
    policy: CapturePolicy,
    on_output: impl FnMut(&[u8]) -> bool,
) -> io::Result<ProcessOutput> {
    run_command_with_policy(command, input, Some(deadline), cancel, on_output, policy)
}

fn run_command_with_policy(
    command: &mut Command,
    input: Option<Arc<Vec<u8>>>,
    deadline: Option<Instant>,
    cancel: Option<&AtomicBool>,
    mut on_output: impl FnMut(&[u8]) -> bool,
    policy: CapturePolicy,
) -> io::Result<ProcessOutput> {
    // On a worker thread the job's own token and deadline apply as well.
    let job = CURRENT_JOB.with(|job| job.borrow().clone());
    let deadline = match (deadline, job.as_ref().and_then(|job| job.deadline)) {
        (Some(left), Some(right)) => Some(left.min(right)),
        (left, right) => left.or(right),
    };
    let cancelled = || {
        cancel.is_some_and(|cancel| cancel.load(Ordering::Relaxed))
            || job
                .as_ref()
                .is_some_and(|job| job.cancelled.load(Ordering::Relaxed))
    };
    #[cfg(all(target_os = "wasi", target_vendor = "wasmer"))]
    wasix_command::prepare(command)?;
    command
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
    command.process_group(0);
    let mut child = OwnedChild::new(command.spawn()?);
    let stdout_state = Arc::new(PipeState::default());
    let stderr_state = Arc::new(PipeState::default());
    let spawned = child.0.as_mut().expect("child was just spawned");
    let stdout = spawned.stdout.take().map(|pipe| {
        spawn_pipe_reader(
            "ov-pipe-stdout",
            pipe,
            policy.stdout,
            Arc::clone(&stdout_state),
            false,
        )
    });
    let stderr = spawned.stderr.take().map(|pipe| {
        spawn_pipe_reader(
            "ov-pipe-stderr",
            pipe,
            Some(policy.stderr),
            Arc::clone(&stderr_state),
            true,
        )
    });
    if let (Some(input), Some(mut pipe)) = (input, spawned.stdin.take()) {
        submit_named(Lane::Io, "ov-pipe-stdin", move || {
            // A child that exits early closes the pipe; that is its answer.
            let _ = pipe.write_all(&input);
        })?;
    }
    let stdout = stdout.transpose()?;
    let stderr = stderr.transpose()?;
    let _stop_readers = StopReaders([Arc::clone(&stdout_state), Arc::clone(&stderr_state)]);
    let mut output = Vec::new();
    let mut errors = Vec::new();
    let mut collect_stdout = |chunk: &[u8]| {
        if let Some(maximum) = policy.stdout {
            append_output(&mut output, chunk, Some(maximum));
        }
        on_output(chunk)
    };
    let mut stdout_open = stdout.is_some();
    let mut exited: Option<(ExitStatus, Instant)> = None;
    let ended = loop {
        if let Some(receive) = &stderr {
            // One bounded burst per poll keeps child/cancellation checks fair.
            for chunk in receive.try_iter().take(4) {
                append_output(&mut errors, &chunk, Some(policy.stderr));
            }
        }
        if stdout_state.exceeded.load(Ordering::Relaxed) {
            break Ended::Stopped;
        }
        if exited.is_none() && child.leader_exited() {
            // Finish native descendants before reaping their leader. WASIX
            // has one admitted child and returns its cached, reaped status.
            let status = child
                .finish()
                .ok_or_else(|| io::Error::other("lost the child"))?;
            exited = Some((status, Instant::now()));
        }
        if let Some((status, at)) = exited {
            // Keep reading what the child wrote before it exited.
            if !stdout_open || at.elapsed() >= PIPE_GRACE {
                break Ended::Exited(status);
            }
        } else if cancelled() || deadline.is_some_and(|due| Instant::now() >= due) {
            // An exit that came first wins: look again before stopping it.
            if child.leader_exited() {
                continue;
            }
            break if deadline.is_some_and(|due| Instant::now() >= due) {
                Ended::TimedOut
            } else {
                Ended::Cancelled
            };
        }
        match stdout.as_ref().filter(|_| stdout_open) {
            Some(receive) => match receive.recv_timeout(CHILD_POLL) {
                Ok(chunk) => {
                    if !collect_stdout(&chunk) {
                        break Ended::Stopped;
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => stdout_open = false,
            },
            None => thread::sleep(CHILD_POLL),
        }
    };
    let mut ended = settled(ended, child.finish());
    let grace = Instant::now() + PIPE_GRACE;
    let mut complete = true;
    if !matches!(ended, Ended::Stopped | Ended::Cancelled) {
        if let Some(receive) = &stdout {
            loop {
                if Instant::now() >= grace {
                    complete = false;
                    break;
                }
                match receive.recv_timeout(grace.saturating_duration_since(Instant::now())) {
                    Ok(chunk) => {
                        if !collect_stdout(&chunk) {
                            ended = Ended::Stopped;
                            break;
                        }
                    }
                    Err(RecvTimeoutError::Disconnected) => break,
                    Err(RecvTimeoutError::Timeout) => {
                        complete = false;
                        break;
                    }
                }
            }
        }
    }
    if let Some(receive) = &stderr {
        // Diagnostic incompleteness never turns a successful exit into failure.
        let drained = drain_pipe(receive, &mut errors, grace, Some(policy.stderr));
        if !drained {
            stderr_state.exceeded.store(true, Ordering::Relaxed);
        }
    }
    check_stdout_capture(&stdout_state, policy.stdout, complete, ended)?;
    if stderr_state.exceeded.load(Ordering::Relaxed) || stderr_state.failed.load(Ordering::Relaxed)
    {
        errors.extend_from_slice(
            format!("\n[stderr truncated after {} bytes]", policy.stderr).as_bytes(),
        );
    }
    Ok(ProcessOutput {
        ended,
        stdout: output,
        stderr: errors,
    })
}

// Called only after exit drains: the leader's successful exit cannot hide
// a reader discovering overflow while its final queued bytes are collected.
fn check_stdout_capture(
    state: &PipeState,
    maximum: Option<usize>,
    complete: bool,
    ended: Ended,
) -> io::Result<()> {
    if state.exceeded.load(Ordering::Relaxed) {
        return Err(io::Error::other(CaptureError::StdoutOverflow(
            maximum.expect("capped reader"),
        )));
    }
    if matches!(ended, Ended::Exited(_)) && (!complete || state.failed.load(Ordering::Relaxed)) {
        return Err(io::Error::other(CaptureError::IncompleteStdout));
    }
    Ok(())
}

/// The final label of a run stopped at its deadline or cancellation. If the
/// leader had exited on its own by the time the group was killed, its status
/// is a normal exit, not SIGKILL, and the run finished: the output is whole.
fn settled(ended: Ended, killed: Option<ExitStatus>) -> Ended {
    match (ended, killed) {
        (Ended::TimedOut | Ended::Cancelled, Some(status)) if status.code().is_some() => {
            Ended::Exited(status)
        }
        _ => ended,
    }
}

/// Runs a worker body, turning a panic into an error.
fn run_guarded<T>(label: &str, work: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    catch_unwind(AssertUnwindSafe(work))
        .map_err(|payload| {
            // The session's panic hook recorded the panic with its location;
            // keep that detail rather than a generic message.
            crate::panic_report::take_thread_notice().unwrap_or_else(|| {
                let message = payload
                    .downcast_ref::<String>()
                    .map(String::as_str)
                    .or_else(|| payload.downcast_ref::<&str>().copied())
                    .unwrap_or("unknown panic");
                format!("{label} worker panicked: {message}")
            })
        })
        .and_then(|result| result)
}

/// A background job on a pool thread named for it (a service job keeps a
/// thread of its own; see [`pool`]). Dropping or cancelling the
/// handle sets the job's cancellation token, which stops any child process
/// the worker runs through its [`WorkerPermit`] and lets long workers return
/// early. The UI stops waiting shortly after the job's deadline.
pub(crate) struct WorkerJob<T> {
    result: UiReceiver<Result<T, String>>,
    control: Arc<JobControl>,
    label: &'static str,
}

#[cfg(test)]
thread_local! {
    static FAIL_NEXT_START: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

impl<T: Send + 'static> WorkerJob<T> {
    #[cfg(test)]
    pub(crate) fn fail_next_start_for_test() {
        FAIL_NEXT_START.set(true);
    }

    pub(crate) fn initiating_context(&self) -> Option<crate::event_trace::Context> {
        self.control.initiating_context
    }

    #[cfg(test)]
    pub(crate) fn expired_for_test() -> (Self, UiSender<Result<T, String>>) {
        let (send, result) = ui_channel(crate::wake::WORKER_RESULTS);
        (
            Self {
                result,
                control: Arc::new(JobControl {
                    cancelled: AtomicBool::new(false),
                    result_ready: AtomicBool::new(false),
                    producer_ended: AtomicBool::new(false),
                    generation: 0,
                    deadline: Some(Instant::now() - DEADLINE_GRACE),
                    initiating_context: None,
                }),
                label: "Source preview",
            },
            send,
        )
    }
    #[cfg(test)]
    pub(crate) fn finished(&self) -> bool {
        Arc::strong_count(&self.control) == 1
    }

    pub(crate) fn spawn(
        label: &'static str,
        work: impl FnOnce(&WorkerPermit) -> Result<T, String> + Send + 'static,
    ) -> Self {
        Self::spawn_with_deadline(label, OPEN_DEADLINE, work)
    }

    /// Retain the owner's completion hook in addition to the mandatory
    /// result-channel notification shared by all workers.
    pub(crate) fn spawn_waking(
        label: &'static str,
        work: impl FnOnce(&WorkerPermit) -> Result<T, String> + Send + 'static,
    ) -> Self {
        Self::spawn_waking_with(label, crate::wake::result_ready, work)
    }

    /// Publish completion before calling an owner-selected notifier.
    pub(crate) fn spawn_waking_with(
        label: &'static str,
        notify: fn(),
        work: impl FnOnce(&WorkerPermit) -> Result<T, String> + Send + 'static,
    ) -> Self {
        Self::spawn_notifying(
            label,
            JobControl::new(OPEN_DEADLINE),
            Some(notify),
            true,
            Some(Lane::Normal),
            work,
        )
    }

    /// Completion notification with an owner-supplied deadline. The ordinary
    /// cancellation and publish-before-wake rules are identical to spawn_waking.
    pub(crate) fn spawn_waking_with_deadline(
        label: &'static str,
        limit: Duration,
        work: impl FnOnce(&WorkerPermit) -> Result<T, String> + Send + 'static,
    ) -> Self {
        Self::spawn_notifying(
            label,
            JobControl::new(limit),
            Some(crate::wake::result_ready),
            true,
            Some(Lane::Normal),
            work,
        )
    }

    pub(crate) fn spawn_with_deadline(
        label: &'static str,
        limit: Duration,
        work: impl FnOnce(&WorkerPermit) -> Result<T, String> + Send + 'static,
    ) -> Self {
        Self::spawn_control(label, JobControl::new(limit), Some(Lane::Normal), work)
    }

    /// Like [`WorkerJob::spawn`], at a lowered CPU priority, so the work
    /// yields to the input loop and to the jobs a frame waits for. It runs
    /// on pool threads kept for such work.
    pub(crate) fn spawn_low_priority(
        label: &'static str,
        work: impl FnOnce(&WorkerPermit) -> Result<T, String> + Send + 'static,
    ) -> Self {
        Self::spawn_control(label, JobControl::new(OPEN_DEADLINE), Some(Lane::Low), work)
    }

    /// Persistent service lifetime belongs to its owner. Individual operations
    /// still impose their own deadline; dropping this handle cancels the pump.
    pub(crate) fn spawn_service(
        label: &'static str,
        work: impl FnOnce(&WorkerPermit) -> Result<T, String> + Send + 'static,
    ) -> Self {
        let control = Arc::new(JobControl {
            cancelled: AtomicBool::new(false),
            result_ready: AtomicBool::new(false),
            producer_ended: AtomicBool::new(false),
            generation: NEXT_GENERATION.fetch_add(1, Ordering::Relaxed),
            deadline: None,
            initiating_context: crate::event_trace::current(),
        });
        Self::spawn_control(label, control, None, work)
    }

    /// Finite owner-controlled work may await a human or server without a
    /// fixed timeout. Completion still publishes before waking the UI.
    pub(crate) fn spawn_service_waking(
        label: &'static str,
        work: impl FnOnce(&WorkerPermit) -> Result<T, String> + Send + 'static,
    ) -> Self {
        let control = Arc::new(JobControl {
            cancelled: AtomicBool::new(false),
            result_ready: AtomicBool::new(false),
            producer_ended: AtomicBool::new(false),
            generation: NEXT_GENERATION.fetch_add(1, Ordering::Relaxed),
            deadline: None,
            initiating_context: crate::event_trace::current(),
        });
        Self::spawn_notifying(
            label,
            control,
            Some(crate::wake::result_ready),
            true,
            None,
            work,
        )
    }

    fn spawn_control(
        label: &'static str,
        control: Arc<JobControl>,
        lane: Option<Lane>,
        work: impl FnOnce(&WorkerPermit) -> Result<T, String> + Send + 'static,
    ) -> Self {
        let trace_task = control.deadline.is_some();
        Self::spawn_notifying(label, control, None, trace_task, lane, work)
    }

    /// A bounded subscription publishes its own typed events, not one span for
    /// its entire lifetime or a duplicate generic worker completion. It waits
    /// on a timer for most of its life, so it runs on the I/O lane.
    pub(crate) fn spawn_observer(
        label: &'static str,
        limit: Duration,
        work: impl FnOnce(&WorkerPermit) -> Result<T, String> + Send + 'static,
    ) -> Self {
        Self::spawn_notifying(
            label,
            JobControl::new(limit),
            None,
            false,
            Some(Lane::Io),
            work,
        )
    }

    /// Finite jobs run on a pool `lane`; a service (`None`) keeps a thread
    /// of its own for its whole lifetime.
    fn spawn_notifying(
        label: &'static str,
        control: Arc<JobControl>,
        notify: Option<fn()>,
        trace_task: bool,
        lane: Option<Lane>,
        work: impl FnOnce(&WorkerPermit) -> Result<T, String> + Send + 'static,
    ) -> Self {
        let worker_control = Arc::clone(&control);
        let (send, mut result) = ui_channel(crate::wake::WORKER_RESULTS);
        let trace = TraceCapture::capture();
        let job = move || {
            let _ending = ResultEnd {
                control: Arc::clone(&worker_control),
                notify,
            };
            let _name = lane.map(|_| pool::job_name(pool::JobTag::Label(label)));
            let permit = WorkerPermit::from_control(worker_control);
            let mut scope = trace.install(trace_task, label);
            let result = with_job(&permit.control, || run_guarded(label, || work(&permit)));
            scope.result(&result);
            publish_result(&send, result, || {
                permit.control.result_ready.store(true, Ordering::Release);
                if let Some(notify) = notify {
                    notify();
                }
            });
            drop(scope);
            crate::event_trace::flush();
        };
        let start = || match lane {
            Some(lane) => pool::submit(lane, Box::new(job)),
            None => thread::Builder::new()
                .name(thread_name(label))
                .spawn(move || {
                    restore_startup_affinity();
                    job();
                })
                .map(drop),
        };
        #[cfg(test)]
        let spawned = if FAIL_NEXT_START.replace(false) {
            drop(start);
            Err(io::Error::other("scripted start failure"))
        } else {
            start()
        };
        #[cfg(not(test))]
        let spawned = start();
        if let Err(error) = spawned {
            let (send, failed) = ui_channel(crate::wake::WORKER_RESULTS);
            publish_result(
                &send,
                Err(format!("Could not start {label} worker: {error}")),
                || {
                    control.result_ready.store(true, Ordering::Release);
                    if let Some(notify) = notify {
                        notify();
                    }
                },
            );
            control.producer_ended.store(true, Ordering::Release);
            crate::event_trace::flush();
            result = failed;
        }
        Self {
            result,
            control,
            label,
        }
    }
}

/// Commit owner metadata between enqueue and the shared channel notification.
/// False means the receiver was dropped; the producer may stop immediately.
pub(crate) fn publish_result<T>(send: &UiSender<T>, result: T, notify: impl FnOnce()) -> bool {
    send.publish_with(result, notify).is_ok()
}

impl<T> WorkerJob<T> {
    /// Publication/producer-end facts are never cleared by probes. An owner
    /// retires its handle only after actually taking or retiring the result.
    pub(crate) fn result_ready(&self) -> bool {
        self.control.result_ready.load(Ordering::Acquire)
            || self.control.producer_ended.load(Ordering::Acquire)
            || self
                .control
                .deadline
                .is_some_and(|due| Instant::now() >= due + DEADLINE_GRACE)
    }

    /// Cancel work while retaining its receiver and any queued result. Owners
    /// can move the job to a worker before disposing potentially large payloads.
    pub(crate) fn cancel(&self) {
        self.control.cancel();
    }

    /// Block on publication while leaving the result for the ordinary owner poll.
    #[cfg(test)]
    pub(crate) fn wait_ready(&mut self) {
        let result = self.wait_result();
        let (send, receive) = ui_channel(crate::wake::WORKER_RESULTS);
        assert!(send.send(result).is_ok());
        self.result = receive;
    }

    pub(crate) fn wait_result(&self) -> Result<T, String> {
        self.result
            .recv()
            .unwrap_or_else(|_| Err(format!("{} worker stopped", self.label)))
    }

    pub(crate) fn poll(&self) -> Option<Result<T, String>> {
        self.poll_clock(Instant::now)
    }

    #[cfg(test)]
    pub(crate) fn poll_at_for_test(&self, now: Instant) -> Option<Result<T, String>> {
        self.poll_clock(|| now)
    }

    fn poll_clock(&self, now: impl FnOnce() -> Instant) -> Option<Result<T, String>> {
        match self.result.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Disconnected) => Some(Err(format!("{} worker stopped", self.label))),
            Err(TryRecvError::Empty)
                if self
                    .control
                    .deadline
                    .is_some_and(|due| now() >= due + DEADLINE_GRACE) =>
            {
                self.control.cancel();
                Some(Err(format!("{} timed out", self.label)))
            }
            Err(TryRecvError::Empty) => None,
        }
    }
}

impl<T> Drop for WorkerJob<T> {
    fn drop(&mut self) {
        self.control.cancel();
    }
}

/// One serialized publisher tags envelopes before send, then commits their
/// sequence. Receivers advance only for envelopes actually removed. The
/// wrap-aware comparison also handles receipt before a delayed commit store.
#[derive(Default)]
pub(crate) struct ResultProgress(AtomicU64);
impl ResultProgress {
    pub(crate) const fn new() -> Self {
        Self(AtomicU64::new(0))
    }
    pub(crate) fn commit(&self, sequence: u64) {
        self.0.store(sequence, Ordering::Release);
    }
    pub(crate) fn committed(&self) -> u64 {
        self.0.load(Ordering::Acquire)
    }
    pub(crate) fn ready_after(&self, consumed: u64) -> bool {
        let distance = self.committed().wrapping_sub(consumed);
        distance != 0 && distance < (1 << 63)
    }
}
pub(crate) struct Published<T> {
    pub(crate) sequence: u64,
    pub(crate) value: T,
}

/// A request and the job control that cancels it.
type Request<R> = (Arc<JobControl>, R, TraceCapture);

/// A serial worker for requests where the latest one matters most, such as
/// the preview of the selected picker candidate. The worker runs one request
/// at a time and always takes the newest one waiting, so requests a newer
/// one replaced before they started never run. A newer request cancels the
/// one running, which stops at its next check of the cancellation token; a
/// result that was already finished is still delivered, marked stale, for
/// the caller to show or drop. There is no debounce and no grace period.
///
/// The worker holds no thread while idle: a request with no drain running
/// submits one to the pool, which takes the waiting requests until none is
/// left and returns its thread.
pub(crate) struct LatestWorker<R, T> {
    requests: Sender<Request<R>>,
    serial: Arc<Serial>,
    results: UiReceiver<Published<(u64, Result<T, String>)>>,
    progress: Arc<ResultProgress>,
    consumed: u64,
    /// The generation the worker last started, which tests wait on.
    #[cfg(test)]
    started: Arc<AtomicU64>,
    /// The generation whose result the worker last sent, which tests wait
    /// on.
    #[cfg(test)]
    finished: Arc<AtomicU64>,
    #[cfg(test)]
    requested_context: Option<crate::event_trace::Context>,
    current: Option<Arc<JobControl>>,
    /// The newest generation delivered, so an older result never replaces
    /// a newer one.
    delivered: u64,
    label: &'static str,
}

/// Takes and runs a [`LatestWorker`]'s waiting requests.
type Drain = Box<dyn FnMut(&AtomicBool) + Send>;

/// The drain of a [`LatestWorker`]: at most one runs at a time, under the
/// mutex, and `running` says one is scheduled or running.
struct Serial {
    running: AtomicBool,
    label: &'static str,
    /// Runs the waiting requests; it clears `running` before it returns.
    drain: Mutex<Drain>,
}

impl Serial {
    /// Makes sure a drain will take a request just sent.
    fn schedule(self: &Arc<Self>) {
        // The request's channel send is a release, not a SeqCst store: this
        // fence and the drain's fence after clearing `running` make the two
        // orders total, so either this swap sees the flag cleared or the
        // drain's last look sees the request.
        fence(Ordering::SeqCst);
        if self.running.swap(true, Ordering::SeqCst) {
            // The drain running clears the flag before its last look at the
            // channel, so it sees this request.
            return;
        }
        let serial = Arc::clone(self);
        let submitted = pool::submit(
            Lane::Normal,
            Box::new(move || {
                let _name = pool::job_name(pool::JobTag::Label(serial.label));
                let _unwinding = ClearOnPanic(&serial.running);
                let mut drain = serial.drain.lock().unwrap_or_else(PoisonError::into_inner);
                drain(&serial.running);
            }),
        );
        if submitted.is_err() {
            // The request waits for the next one; its owner's poll reports
            // the deadline.
            self.running.store(false, Ordering::SeqCst);
        }
    }
}

/// Clears a drain's `running` flag when a panic outside the guarded work
/// (a wake-up, the trace scope) unwinds the drain, so the next request
/// schedules a new one instead of waiting for its deadline.
struct ClearOnPanic<'a>(&'a AtomicBool);

impl Drop for ClearOnPanic<'_> {
    fn drop(&mut self) {
        if thread::panicking() {
            self.0.store(false, Ordering::SeqCst);
        }
    }
}

/// A result from [`LatestWorker::poll`].
#[derive(Debug, PartialEq)]
pub(crate) enum Latest<T> {
    /// The result of the latest request; nothing is pending any more.
    Current(Result<T, String>),
    /// A successful result of a request a newer one replaced while it ran;
    /// the latest request is still pending.
    Stale(T),
}

impl<R: Send + 'static, T: Send + 'static> LatestWorker<R, T> {
    pub(crate) fn spawn(
        label: &'static str,
        work: impl Fn(&WorkerPermit, R) -> Result<T, String> + Send + 'static,
    ) -> Self {
        Self::spawn_notifying(label, None, work)
    }

    /// Retain the foreground owner's completion hook. Both factories publish
    /// their result through the shared notifying channel.
    pub(crate) fn spawn_waking(
        label: &'static str,
        work: impl Fn(&WorkerPermit, R) -> Result<T, String> + Send + 'static,
    ) -> Self {
        Self::spawn_notifying(label, Some(crate::wake::result_ready), work)
    }

    fn spawn_notifying(
        label: &'static str,
        notify: Option<fn()>,
        work: impl Fn(&WorkerPermit, R) -> Result<T, String> + Send + 'static,
    ) -> Self {
        let (requests, receive_requests) = mpsc::channel::<Request<R>>();
        let (send_results, results) = ui_channel(crate::wake::WORKER_RESULTS);
        let started = Arc::new(AtomicU64::new(0));
        let worker_started = Arc::clone(&started);
        let finished = Arc::new(AtomicU64::new(0));
        let worker_finished = Arc::clone(&finished);
        let progress = Arc::new(ResultProgress::new());
        let publication = Arc::clone(&progress);
        let mut sequence = 0u64;
        let drain = move |running: &AtomicBool| loop {
            let mut next = match receive_requests.try_recv() {
                Ok(next) => next,
                Err(TryRecvError::Disconnected) => return,
                Err(TryRecvError::Empty) => {
                    running.store(false, Ordering::SeqCst);
                    // Pairs with the fence in `schedule` (see there).
                    fence(Ordering::SeqCst);
                    // A request sent before the store saw the flag set and
                    // left it to this drain.
                    match receive_requests.try_recv() {
                        Ok(next) => {
                            running.store(true, Ordering::SeqCst);
                            next
                        }
                        Err(_) => return,
                    }
                }
            };
            while let Ok(newer) = receive_requests.try_recv() {
                next = newer;
            }
            let (control, request, trace) = next;
            // Publish the start (tests wait on it), then skip a request
            // cancelled while it waited.
            worker_started.store(control.generation, Ordering::SeqCst);
            if control.cancelled.load(Ordering::SeqCst) {
                continue;
            }
            let permit = WorkerPermit::from_control(Arc::clone(&control));
            let mut scope = trace.install(true, label);
            let result = with_job(&control, || run_guarded(label, || work(&permit, request)));
            scope.result(&result);
            sequence = sequence.wrapping_add(1);
            let published = send_results
                .publish(Published {
                    sequence,
                    value: (control.generation, result),
                })
                .is_ok();
            if published {
                publication.commit(sequence);
            }
            if let (true, Some(notify)) = (published, notify) {
                notify();
            }
            drop(scope);
            crate::event_trace::flush();
            if !published {
                // The owner is gone; nothing more can be asked.
                return;
            }
            worker_finished.store(control.generation, Ordering::SeqCst);
        };
        Self {
            requests,
            serial: Arc::new(Serial {
                running: AtomicBool::new(false),
                label,
                drain: Mutex::new(Box::new(drain)),
            }),
            results,
            progress,
            consumed: 0,
            #[cfg(test)]
            started,
            #[cfg(test)]
            finished,
            #[cfg(test)]
            requested_context: None,
            current: None,
            delivered: 0,
            label,
        }
    }

    /// The context the latest request captured, even once its result is taken.
    #[cfg(test)]
    pub(crate) fn requested_context(&self) -> Option<crate::event_trace::Context> {
        self.requested_context
    }

    /// Makes `request` the latest one and returns its generation. The one
    /// before it is cancelled, waiting or running (see the type).
    pub(crate) fn request(&mut self, request: R) -> u64 {
        if let Some(previous) = self.current.take() {
            previous.cancel();
        }
        let control = JobControl::new(OPEN_DEADLINE);
        let generation = control.generation;
        #[cfg(test)]
        {
            self.requested_context = control.initiating_context;
        }
        let _ = self
            .requests
            .send((Arc::clone(&control), request, TraceCapture::capture()));
        self.serial.schedule();
        self.current = Some(control);
        generation
    }

    /// The newest result ready: the latest request's result, or else the
    /// newest stale result of a request that finished before a newer one
    /// cancelled it. Every result ready is taken at once, so results that
    /// pile up between polls (fast loads during a held key) never come out
    /// one per poll behind the selection: only the newest is delivered, and
    /// none at all once the latest request's own result is there. Failures
    /// of superseded requests and results older than one already delivered
    /// are dropped.
    pub(crate) fn poll(&mut self) -> Option<Latest<T>> {
        let current = self.current.as_ref()?;
        let mut newest_stale = None;
        loop {
            match self.results.try_recv() {
                Ok(Published {
                    sequence,
                    value: (generation, result),
                }) if generation == current.generation => {
                    self.consumed = sequence;
                    self.current = None;
                    self.delivered = generation;
                    return Some(Latest::Current(result));
                }
                Ok(Published {
                    sequence,
                    value: (generation, result),
                }) => {
                    self.consumed = sequence;
                    if generation <= self.delivered {
                        continue;
                    }
                    if let Ok(value) = result {
                        self.delivered = generation;
                        newest_stale = Some(value);
                    }
                }
                Err(TryRecvError::Empty) => {
                    // Publication may race the empty channel probe. Recheck
                    // the committed fact before leaving this collection call.
                    if self.result_ready() {
                        continue;
                    }
                    if let Some(value) = newest_stale {
                        return Some(Latest::Stale(value));
                    }
                    if current
                        .deadline
                        .is_none_or(|due| Instant::now() < due + DEADLINE_GRACE)
                    {
                        return None;
                    }
                    self.cancel();
                    return Some(Latest::Current(Err(format!("{} timed out", self.label))));
                }
                Err(TryRecvError::Disconnected) => {
                    self.current = None;
                    return Some(Latest::Current(Err(format!(
                        "{} worker stopped",
                        self.label
                    ))));
                }
            }
        }
    }
}

impl<R, T> LatestWorker<R, T> {
    pub(crate) fn result_ready(&self) -> bool {
        self.current.is_some() && self.progress.ready_after(self.consumed)
    }

    pub(crate) fn pending(&self) -> bool {
        self.current.is_some()
    }

    /// Waits until the worker has sent the latest request's result.
    #[cfg(test)]
    pub(crate) fn wait_finished(&self) {
        let Some(current) = &self.current else {
            return;
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        while self.finished.load(Ordering::SeqCst) != current.generation {
            assert!(
                Instant::now() < deadline,
                "the latest request never finished"
            );
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// Cancels the latest request; no result older than it is delivered,
    /// even one that is already on its way.
    pub(crate) fn cancel(&mut self) {
        if let Some(control) = self.current.take() {
            control.cancel();
            self.delivered = self.delivered.max(control.generation);
        }
    }
}

impl<R, T> Drop for LatestWorker<R, T> {
    fn drop(&mut self) {
        // Dropping the request channel also ends the worker thread.
        self.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn result_progress_handles_early_receipt_empty_probes_and_wrap() {
        let progress = ResultProgress::new();
        let mut consumed = 0;
        assert!(!progress.ready_after(consumed));
        // Receiver already removed envelope 1, before its delayed commit.
        consumed = 1;
        assert!(!progress.ready_after(consumed));
        progress.commit(1);
        assert!(!progress.ready_after(consumed));
        progress.commit(2);
        // Probing cannot acknowledge envelope 2; only its removal can.
        for _ in 0..32 {
            assert!(progress.ready_after(consumed));
        }
        consumed = 2;
        assert!(!progress.ready_after(consumed));
        progress.commit(u64::MAX);
        assert!(progress.ready_after(u64::MAX - 1));
        progress.commit(0);
        assert!(progress.ready_after(u64::MAX));
        assert!(!progress.ready_after(0));
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..32 {
                assert!(!progress.ready_after(0));
            }
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    fn job_readiness_is_nonconsuming_and_deadlines_are_authoritative() {
        let (release, receive) = mpsc::channel();
        let job = WorkerJob::spawn("One-shot readiness", move |_| {
            receive.recv().unwrap();
            Ok(42)
        });
        assert!(!job.result_ready());
        release.send(()).unwrap();
        let until = Instant::now() + Duration::from_secs(5);
        while !job.result_ready() {
            assert!(Instant::now() < until);
            thread::yield_now();
        }
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..32 {
                assert!(job.result_ready());
            }
        });
        assert_eq!(allocations, 0);
        assert_eq!(job.poll().unwrap().unwrap(), 42);
        let (expired, _sender) = WorkerJob::<()>::expired_for_test();
        assert!(expired.result_ready());
    }

    #[test]
    fn successful_detached_launcher_preserves_its_background_child() {
        let fixture = crate::test_fixtures::FixtureDir::new(&[]);
        std::fs::create_dir_all(fixture.path()).unwrap();
        let pid_file = fixture.path().join("detached-pids");
        let child_file = pid_file.clone();
        let job = WorkerJob::spawn_service("Detached launcher fixture", move |permit| {
            let mut command = Command::new("sh");
            command.args([
                "-c",
                r#"sleep 30 & printf '%s %s' "$$" "$!" >"$1" || exit 7; exit 0"#,
                "sh",
            ]);
            command.arg(child_file);
            permit
                .run_detached(&mut command, Duration::from_secs(2))
                .map_err(|error| error.to_string())
        });
        assert!(matches!(job.wait_result().unwrap(), Ended::Exited(status) if status.success()));
        let pids = std::fs::read_to_string(pid_file).unwrap();
        let mut pids = pids
            .split_whitespace()
            .map(|pid| pid.parse::<i32>().unwrap());
        let group = pids.next().unwrap();
        let child = pids.next().unwrap();
        // SAFETY: the fixture wrote these identifiers before its leader exited.
        // The still-live descendant reserves the group until the explicit kill.
        struct Cleanup(i32, i32);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                // SAFETY: only kill if the disposable descendant still reserves
                // the same group. Never signal a possibly reused group ID.
                unsafe {
                    if libc::getpgid(self.1) == self.0 {
                        libc::kill(-self.0, libc::SIGKILL);
                    }
                }
            }
        }
        let cleanup = Cleanup(group, child);
        let live_group = unsafe { libc::getpgid(child) };
        assert_eq!(live_group, group, "successful detached child must survive");
        assert!(!live_groups().contains(&group));
        drop(cleanup);
    }

    #[test]
    fn service_awaiting_has_no_fixed_deadline_and_remains_cancellable() {
        let (ready, started) = mpsc::channel();
        let (done, completed) = mpsc::channel();
        let job = WorkerJob::spawn_service("Await without editing timeout", move |permit| {
            assert!(permit.deadline().is_none());
            ready.send(()).unwrap();
            let mut command = Command::new("sh");
            command.args(["-c", "sleep 30"]);
            let result = permit
                .run_awaiting(&mut command, 64, 64)
                .map_err(|error| error.to_string());
            done.send(result.map(|output| output.ended)).unwrap();
            Ok(())
        });
        started.recv_timeout(Duration::from_secs(2)).unwrap();
        drop(job);
        assert_eq!(
            completed
                .recv_timeout(Duration::from_secs(2))
                .unwrap()
                .unwrap(),
            Ended::Cancelled
        );
    }

    #[test]
    fn worker_capability_cannot_cross_threads_or_be_a_spawnable_job_result() {
        // There is exactly one inferred implementation when the forbidden
        // bound is absent. Implementing that bound makes this expression
        // ambiguous and fails compilation, rather than failing at runtime.
        macro_rules! assert_not_impl {
            ($value:ty: $bound:path) => {{
                trait Ambiguous<Marker> {
                    fn check() {}
                }
                impl<T: ?Sized> Ambiguous<()> for T {}
                impl<T: ?Sized + $bound> Ambiguous<u8> for T {}
                let _ = <$value as Ambiguous<_>>::check;
            }};
        }
        assert_not_impl!(WorkerPermit: Send);
        assert_not_impl!(WorkerPermit: Sync);
        assert_not_impl!(&'static WorkerPermit: Send);
        assert_not_impl!(WorkerJob<WorkerPermit>: Send);
        // WorkerJob's constructors require a Send result, so a permit cannot
        // escape to its UI owner through the result channel. Only the shared
        // cancellation/deadline control is transferable to a new worker.
        fn transferable<T: Send + Sync>() {}
        transferable::<Arc<JobControl>>();
    }
    fn expired_control() -> Arc<JobControl> {
        Arc::new(JobControl {
            cancelled: AtomicBool::new(false),
            result_ready: AtomicBool::new(false),
            producer_ended: AtomicBool::new(false),
            generation: 0,
            deadline: Some(Instant::now() - DEADLINE_GRACE),
            initiating_context: None,
        })
    }

    #[test]
    fn worker_context_propagates_and_parent_context_is_restored() {
        let context = crate::event_trace::Context::root(crate::event_trace::new_event_id());
        let guard = crate::event_trace::context_guard(context);
        let job = WorkerJob::spawn("Trace parent", |_| Ok(crate::event_trace::current()));
        let child = wait_for(&job).unwrap().unwrap();
        assert_eq!(child.event_id, context.event_id);
        assert_eq!(child.trace_id, context.trace_id);
        assert_eq!(crate::event_trace::current(), Some(context));
        drop(guard);
        assert_eq!(crate::event_trace::current(), None);
    }

    #[test]
    fn worker_suppression_is_propagated_without_suppressing_its_parent_afterward() {
        let context = crate::event_trace::Context::root(crate::event_trace::new_event_id());
        let _context = crate::event_trace::context_guard(context);
        let suppressed = crate::event_trace::suppress();
        let job = WorkerJob::spawn("Trace suppressed", |_| {
            Ok((
                crate::event_trace::is_suppressed(),
                crate::event_trace::current(),
            ))
        });
        drop(suppressed);
        assert_eq!(wait_for(&job).unwrap(), (true, None));
        assert!(!crate::event_trace::is_suppressed());
        assert_eq!(crate::event_trace::current(), Some(context));
    }

    #[test]
    fn causal_handoff_and_restore_allocate_nothing() {
        let context = crate::event_trace::Context::root(crate::event_trace::new_event_id());
        let _context = crate::event_trace::context_guard(context);
        let command = crate::event_trace::CommandIdentity {
            namespace: &["core"],
            mode: None,
            name: "next-line",
        };
        let _command = crate::event_trace::command_guard(Some(command));
        let _warm = TraceCapture::capture();
        let ((), allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..1024 {
                let capture = TraceCapture::capture();
                let scope = capture.install(false, "Trace handoff");
                assert_eq!(crate::event_trace::current(), Some(context));
                assert_eq!(crate::event_trace::current_command(), Some(command));
                let nested = TraceCapture::capture();
                let nested_scope = nested.install(false, "Nested handoff");
                assert_eq!(crate::event_trace::current_command(), Some(command));
                drop(nested_scope);
                drop(scope);
                assert_eq!(crate::event_trace::current_command(), Some(command));
            }
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    fn named_worker_subtasks_restore_context_on_success_and_error() {
        let context = crate::event_trace::Context::root(crate::event_trace::new_event_id());
        let _context = crate::event_trace::context_guard(context);
        let permit = WorkerPermit::for_test();
        let result = permit.trace_task("Trace child", || {
            let child = crate::event_trace::current().unwrap();
            assert_eq!(child.event_id, context.event_id);
            assert_eq!(child.trace_id, context.trace_id);
            let nested: Result<(), String> =
                permit.trace_task("Trace nested", || Err("expected failure".to_owned()));
            assert_eq!(nested.unwrap_err(), "expected failure");
            assert_eq!(crate::event_trace::current(), Some(child));
            Ok(42)
        });
        assert_eq!(result.unwrap(), 42);
        assert_eq!(crate::event_trace::current(), Some(context));
        permit.control.cancel();
        let cancelled = permit.trace_task("Trace cancelled", || -> Result<(), String> {
            panic!("cancelled subtasks never execute")
        });
        assert_eq!(cancelled.unwrap_err(), "cancelled");
        assert_eq!(crate::event_trace::current(), Some(context));
    }

    #[test]
    fn warm_named_worker_subtasks_allocate_nothing() {
        let context = crate::event_trace::Context::root(crate::event_trace::new_event_id());
        let _context = crate::event_trace::context_guard(context);
        let permit = WorkerPermit::for_test();
        permit.trace_task("Trace phase", || Ok(())).unwrap();
        let ((), allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..128 {
                permit.trace_task("Trace phase", || Ok(())).unwrap();
            }
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    fn persistent_worker_installs_each_request_context_independently() {
        let mut worker = LatestWorker::spawn("Trace requests", |_, ()| {
            Ok((
                crate::event_trace::current(),
                crate::event_trace::current_command(),
            ))
        });
        for name in ["next-line", "previous-line"] {
            let context = crate::event_trace::Context::root(crate::event_trace::new_event_id());
            let guard = crate::event_trace::context_guard(context);
            let command = crate::event_trace::CommandIdentity {
                namespace: &["core"],
                mode: None,
                name,
            };
            let command_guard = crate::event_trace::command_guard(Some(command));
            worker.request(());
            drop(command_guard);
            drop(guard);
            let until = Instant::now() + Duration::from_secs(5);
            loop {
                if let Some(Latest::Current(result)) = worker.poll() {
                    let (child, child_command) = result.unwrap();
                    let child = child.unwrap();
                    assert_eq!(child.event_id, context.event_id);
                    assert_eq!(child.trace_id, context.trace_id);
                    assert_eq!(child_command, Some(command));
                    break;
                }
                assert!(Instant::now() < until);
                thread::yield_now();
            }
        }
        worker.request(());
        let until = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(Latest::Current(result)) = worker.poll() {
                assert_eq!(result.unwrap(), (None, None));
                break;
            }
            assert!(Instant::now() < until);
            thread::yield_now();
        }
        assert_eq!(crate::event_trace::current(), None);
    }

    #[test]
    fn persistent_service_has_owner_cancellation_without_a_job_deadline() {
        let (ready, started) = mpsc::channel();
        let (continue_work, continued) = mpsc::channel();
        let (done, stopped) = mpsc::channel();
        let service = WorkerJob::spawn_service("Fixture service", move |permit| {
            assert_eq!(permit.deadline(), None);
            assert!(permit.check().is_ok());
            ready.send(()).unwrap();
            continued.recv().unwrap();
            assert_eq!(permit.check().unwrap_err(), "cancelled");
            done.send(()).unwrap();
            Ok(())
        });
        started.recv().unwrap();
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..1000 {
                assert!(service.poll().is_none());
            }
        });
        assert_eq!(allocations, 0);
        drop(service);
        continue_work.send(()).unwrap();
        stopped.recv().unwrap();
    }

    #[test]
    fn stuck_open_has_a_ui_visible_deadline() {
        let (_send, result) = ui_channel(crate::wake::WORKER_RESULTS);
        let job: WorkerJob<()> = WorkerJob {
            result,
            control: expired_control(),
            label: "Source preview",
        };
        assert!(matches!(job.poll(), Some(Err(error)) if error.contains("timed out")));
        assert!(job.control.cancelled.load(Ordering::Relaxed));
    }

    fn wait_for<T>(job: &WorkerJob<T>) -> Result<T, String> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(result) = job.poll() {
                return result;
            }
            assert!(Instant::now() < deadline, "worker did not finish");
            thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn worker_threads_are_named() {
        let first = WorkerJob::spawn("File preview", |_| Ok(current_thread_name()));
        let second = WorkerJob::spawn("Project scan", |_| Ok(current_thread_name()));
        assert_eq!(
            wait_for(&first).unwrap().as_deref(),
            Some("ov-file-preview")
        );
        assert_eq!(
            wait_for(&second).unwrap().as_deref(),
            Some("ov-project-scan")
        );
        assert_eq!(thread_name("Source open (x)"), "ov-source-open-x-");
        // Detached work runs on a pool thread that carries its name.
        let (send, receive) = mpsc::channel();
        spawn_named("ov-named-test", move || {
            let comm = std::fs::read_to_string("/proc/thread-self/comm").unwrap_or_default();
            let _ = send.send((
                current_thread_name(),
                thread::current().name() == Some("ov-pool"),
                comm,
            ));
        });
        let (name, pooled, comm) = receive.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(name.as_deref(), Some("ov-named-test"));
        assert!(pooled, "detached work did not run on a pool thread");
        if cfg!(target_os = "linux") {
            assert_eq!(comm.trim_end(), "ov-named-test");
        }
    }

    fn process_exists(pid: u32) -> bool {
        std::path::Path::new(&format!("/proc/{pid}")).exists()
    }

    #[test]
    fn dropping_a_job_kills_and_reaps_its_child() {
        let (pid_send, pid_receive) = mpsc::channel();
        let job = WorkerJob::spawn("Child test", move |permit| {
            let mut command = Command::new("sh");
            command.args(["-c", "echo $$; exec sleep 30"]);
            let output = permit
                .run_streaming(&mut command, Duration::from_secs(30), |chunk| {
                    let _ = pid_send.send(String::from_utf8_lossy(chunk).trim().to_owned());
                    true
                })
                .map_err(|error| error.to_string())?;
            Ok(output.ended)
        });
        let pid: u32 = pid_receive
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .parse()
            .unwrap();
        assert!(process_exists(pid));
        drop(job);
        let deadline = Instant::now() + Duration::from_secs(5);
        while process_exists(pid) {
            assert!(Instant::now() < deadline, "child {pid} outlived its job");
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn deadlines_are_enforced_in_process_and_keep_partial_output() {
        let started = Instant::now();
        let mut command = Command::new("sh");
        command.args(["-c", "echo partial; exec sleep 30"]);
        let output = run_command(
            &mut command,
            None,
            Instant::now() + Duration::from_millis(200),
            None,
            crate::worker::CapturePolicy::stdout(1024 * 1024),
            |_| true,
        )
        .unwrap();
        assert_eq!(output.ended, Ended::TimedOut);
        assert_eq!(output.stdout, b"partial\n");
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn stopping_a_stream_kills_the_child_and_input_is_fed_concurrently() {
        let input = Arc::new(b"line\n".repeat(100_000));
        let mut command = Command::new("cat");
        let output = run_command(
            &mut command,
            Some(Arc::clone(&input)),
            Instant::now() + Duration::from_secs(10),
            None,
            crate::worker::CapturePolicy::stdout(1024 * 1024),
            |_| true,
        )
        .unwrap();
        assert!(output.success());
        assert_eq!(output.stdout.len(), input.len());
        let mut command = Command::new("yes");
        let output = run_command(
            &mut command,
            None,
            Instant::now() + Duration::from_secs(10),
            None,
            crate::worker::CapturePolicy::stdout(1024 * 1024),
            |_| false,
        )
        .unwrap();
        assert_eq!(output.ended, Ended::Stopped);
    }

    #[test]
    fn a_missing_program_is_a_spawn_error() {
        let error = run_command(
            &mut Command::new("/nonexistent/ov-tool"),
            None,
            Instant::now() + Duration::from_secs(1),
            None,
            crate::worker::CapturePolicy::stdout(1024 * 1024),
            |_| true,
        )
        .err()
        .unwrap();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn bounded_process_output_accepts_exact_caps_and_empty_pipes() {
        let permit = WorkerPermit::for_test();
        let mut command = Command::new("sh");
        command.args(["-c", "printf abc; printf xy >&2"]);
        let output = permit
            .run_bounded(&mut command, Duration::from_secs(2), 3, 2)
            .unwrap();
        assert!(output.success());
        assert_eq!(output.stdout, b"abc");
        assert_eq!(output.stderr, b"xy");
        let output = permit
            .run_bounded(&mut Command::new("true"), Duration::from_secs(2), 0, 0)
            .unwrap();
        assert!(output.success());
    }

    #[test]
    fn rapid_exit_cannot_hide_stdout_overflow() {
        let permit = WorkerPermit::for_test();
        for script in ["printf abcd", "printf abcd; printf abcd >&2"] {
            for _ in 0..12 {
                let mut command = Command::new("sh");
                command.args(["-c", script]);
                let error = permit
                    .run_bounded(&mut command, Duration::from_secs(2), 3, 3)
                    .err()
                    .expect("overflow must fail even after rapid exit");
                assert_eq!(
                    error.to_string(),
                    "stdout exceeded capture limit of 3 bytes"
                );
            }
        }
    }

    #[test]
    fn overflow_published_during_exit_drain_overrides_success() {
        struct Gated {
            release: Receiver<()>,
            bytes: std::io::Cursor<Vec<u8>>,
        }
        impl Read for Gated {
            fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
                self.release.recv().unwrap();
                self.bytes.read(buffer)
            }
        }
        let state = Arc::new(PipeState::default());
        let (release, gate) = mpsc::sync_channel(1);
        let receive = spawn_pipe_reader(
            "ov-pipe-stdout",
            Gated {
                release: gate,
                bytes: std::io::Cursor::new(b"abcd".to_vec()),
            },
            Some(3),
            Arc::clone(&state),
            false,
        )
        .unwrap();
        use std::os::unix::process::ExitStatusExt;
        let ended = Ended::Exited(ExitStatus::from_raw(0));
        // The leader's zero exit is already known; the reader has not yet
        // touched its last bytes. Only the exit drain can discover overflow.
        check_stdout_capture(&state, Some(3), true, ended).unwrap();
        release.send(()).unwrap();
        let mut bytes = Vec::new();
        assert!(drain_pipe(
            &receive,
            &mut bytes,
            Instant::now() + Duration::from_secs(5),
            Some(3)
        ));
        assert_eq!(bytes, b"abc");
        let error = check_stdout_capture(&state, Some(3), true, ended).unwrap_err();
        assert_eq!(
            error.to_string(),
            "stdout exceeded capture limit of 3 bytes"
        );
    }

    #[test]
    fn optional_process_results_keep_capture_failures() {
        for (script, expected) in [("printf abc", true), ("printf abc; exit 7", false)] {
            let mut command = Command::new("sh");
            command.args(["-c", script]);
            let output = ProcessOutput::optional(WorkerPermit::for_test().run_bounded(
                &mut command,
                Duration::from_secs(2),
                3,
                0,
            ))
            .unwrap();
            assert_eq!(output.is_some(), expected);
        }
        assert!(
            ProcessOutput::optional(Err(io::Error::from(io::ErrorKind::NotFound)))
                .unwrap()
                .is_none()
        );
        let mut command = Command::new("sh");
        command.args(["-c", "printf abcd"]);
        let error = ProcessOutput::optional(WorkerPermit::for_test().run_bounded(
            &mut command,
            Duration::from_secs(2),
            3,
            0,
        ))
        .err()
        .expect("optional output must not swallow overflow");
        assert_eq!(
            error.to_string(),
            "stdout exceeded capture limit of 3 bytes"
        );
        assert!(error.get_ref().unwrap().is::<CaptureError>());
        let error = ProcessOutput::optional(Err(io::Error::other(CaptureError::IncompleteStdout)))
            .err()
            .expect("incomplete capture is not optional absence");
        assert_eq!(
            error.to_string(),
            "stdout capture incomplete after child exit"
        );
    }

    #[test]
    fn stderr_excerpt_preserves_exit_status_and_marks_only_excess() {
        for (bytes, status) in [(3, 0), (4, 0), (400_000, 0), (400_000, 7)] {
            let mut command = Command::new("sh");
            command.args([
                "-c",
                &format!("head -c {bytes} /dev/zero >&2; printf ok; exit {status}"),
            ]);
            let output = WorkerPermit::for_test()
                .run_bounded(&mut command, Duration::from_secs(2), 2, 3)
                .unwrap();
            assert_eq!(output.code(), Some(status));
            assert_eq!(output.stdout, b"ok");
            assert_eq!(&output.stderr[..3], &[0; 3]);
            if bytes == 3 {
                assert_eq!(output.stderr.len(), 3);
            } else {
                assert_eq!(&output.stderr[3..], b"\n[stderr truncated after 3 bytes]");
            }
        }
    }

    /// A pipe reader is a named pool job that ends at end of file.
    #[test]
    fn pipe_readers_run_as_named_pool_jobs() {
        struct Probe(Option<mpsc::Sender<(Option<String>, bool)>>);
        impl Read for Probe {
            fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
                let Some(send) = self.0.take() else {
                    return Ok(0);
                };
                let pooled = thread::current().name() == Some("ov-pool");
                let _ = send.send((current_thread_name(), pooled));
                buffer[..2].copy_from_slice(b"ok");
                Ok(2)
            }
        }
        let (send, receive) = mpsc::channel();
        let chunks = spawn_pipe_reader(
            "ov-pipe-stdout",
            Probe(Some(send)),
            None,
            Arc::new(PipeState::default()),
            false,
        )
        .unwrap();
        let (name, pooled) = receive.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(name.as_deref(), Some("ov-pipe-stdout"));
        assert!(pooled, "the pipe reader did not run on a pool thread");
        assert_eq!(chunks.recv_timeout(Duration::from_secs(5)).unwrap(), b"ok");
        // End of file ends the job and closes its channel.
        assert_eq!(
            chunks.recv_timeout(Duration::from_secs(5)),
            Err(RecvTimeoutError::Disconnected)
        );
    }

    #[test]
    fn stdout_and_combined_floods_fail_without_deadlock() {
        for script in ["exec yes", "yes >&2 & exec yes"] {
            let mut command = Command::new("sh");
            command.args(["-c", script]);
            let error = WorkerPermit::for_test()
                .run_bounded(&mut command, Duration::from_secs(2), 70_000, 70_000)
                .err()
                .expect("stdout flood must fail");
            assert_eq!(
                error.to_string(),
                "stdout exceeded capture limit of 70000 bytes"
            );
        }
    }

    #[test]
    fn callback_only_stdout_is_complete_without_retained_copy() {
        let mut command = Command::new("sh");
        command.args(["-c", "head -c 2000000 /dev/zero; printf problem >&2"]);
        let mut delivered = 0;
        let output = WorkerPermit::for_test()
            .run_streaming(&mut command, Duration::from_secs(5), |chunk| {
                delivered += chunk.len();
                assert!(chunk.len() <= 64 * 1024);
                assert!(chunk.iter().all(|byte| *byte == 0));
                true
            })
            .unwrap();
        assert!(output.success());
        assert_eq!(delivered, 2_000_000);
        assert!(output.stdout.is_empty());
        assert_eq!(output.stdout.capacity(), 0);
        assert_eq!(output.stderr, b"problem");
    }

    #[test]
    fn dropping_full_pipe_queue_releases_reader() {
        struct Producer {
            reads: usize,
            blocked: mpsc::SyncSender<()>,
            dropped: mpsc::SyncSender<()>,
        }
        impl Read for Producer {
            fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
                self.reads += 1;
                // Four queued chunks fill the channel. The fifth read can
                // finish, but its send cannot until receive or disconnect.
                if self.reads == 5 {
                    self.blocked.send(()).unwrap();
                }
                buffer.fill(0);
                Ok(buffer.len())
            }
        }
        impl Drop for Producer {
            fn drop(&mut self) {
                let _ = self.dropped.send(());
            }
        }
        let (blocked, blocked_receive) = mpsc::sync_channel(1);
        let (dropped, dropped_receive) = mpsc::sync_channel(1);
        let receive = spawn_pipe_reader(
            "ov-pipe-stdout",
            Producer {
                reads: 0,
                blocked,
                dropped,
            },
            None,
            Arc::new(PipeState::default()),
            false,
        )
        .unwrap();
        blocked_receive
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        drop(receive);
        dropped_receive
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
    }

    #[test]
    fn callback_stop_and_cancellation_release_flooding_children() {
        for stop in [true, false] {
            let (entered, receive) = mpsc::sync_channel(1);
            let (resume, resumed) = mpsc::sync_channel(1);
            let job = WorkerJob::spawn("Capture cancellation fixture", move |permit| {
                let mut first = true;
                let mut calls = 0;
                let mut command = Command::new("sh");
                command.args(["-c", "yes >&2 & exec yes"]);
                permit
                    .run_streaming(&mut command, Duration::from_secs(10), |_| {
                        calls += 1;
                        if first {
                            first = false;
                            entered.send(()).unwrap();
                            resumed.recv().unwrap();
                        }
                        !stop
                    })
                    .map(|output| (output.ended, calls))
                    .map_err(|error| error.to_string())
            });
            receive.recv_timeout(Duration::from_secs(5)).unwrap();
            if !stop {
                job.control.cancel();
            }
            resume.send(()).unwrap();
            assert_eq!(
                wait_for(&job).unwrap(),
                (
                    if stop {
                        Ended::Stopped
                    } else {
                        Ended::Cancelled
                    },
                    1
                )
            );
        }
    }

    #[test]
    fn bounded_stderr_beyond_queue_capacity_is_collected_while_child_runs() {
        let permit = WorkerPermit::for_test();
        let mut command = Command::new("sh");
        command.args(["-c", "head -c 400000 /dev/zero >&2; printf end"]);
        let output = permit
            .run_bounded(&mut command, Duration::from_secs(2), 3, 400_000)
            .unwrap();
        assert!(output.success());
        assert_eq!(output.stdout, b"end");
        assert_eq!(output.stderr.len(), 400_000);
        assert!(output.stdout.capacity() <= 3);
        assert!(output.stderr.capacity() <= 400_000);
    }

    #[test]
    fn bounded_process_preserves_deadline_and_cancellation() {
        let permit = WorkerPermit::for_test();
        let mut command = Command::new("sh");
        command.args(["-c", "printf abc; exec sleep 30"]);
        let output = permit
            .run_bounded(&mut command, Duration::from_millis(30), 3, 0)
            .unwrap();
        assert_eq!(output.ended, Ended::TimedOut);
        assert_eq!(output.stdout, b"abc");
        let (send, receive) = mpsc::channel();
        let job = WorkerJob::spawn("Bounded cancellation fixture", move |permit| {
            send.send(permit.control.clone()).unwrap();
            let mut command = Command::new("sleep");
            command.arg("30");
            permit
                .run_bounded(&mut command, Duration::from_secs(30), 0, 0)
                .map(|output| output.ended)
                .map_err(|error| error.to_string())
        });
        let control = receive.recv_timeout(Duration::from_secs(2)).unwrap();
        control.cancel();
        assert_eq!(wait_for(&job).unwrap(), Ended::Cancelled);
    }
    /// Every background thread is named `ov-…`: production code starts
    /// threads only through a named builder, `spawn_named`, `spawn_dedicated`
    /// or `WorkerJob`.
    /// Checks the source of every crate in the workspace: no bare
    /// `thread::spawn`, no `spawn` imported bare, no scoped threads, and a
    /// `.name(` between every `thread::Builder::new()` and its `.spawn(`.
    #[test]
    fn production_threads_are_all_named() {
        fn sources(directory: &std::path::Path, found: &mut Vec<std::path::PathBuf>) {
            for entry in std::fs::read_dir(directory).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    sources(&path, found);
                } else if path.extension().is_some_and(|extension| extension == "rs") {
                    found.push(path);
                }
            }
        }
        let mut files = Vec::new();
        // `cargo test` sets the variable at run time too, and then the
        // sources must be there. A test executable run on its own, such as a
        // retained control, has only the build-time path; when that checkout
        // is gone there is no source to check.
        let workspace = match std::env::var_os("CARGO_MANIFEST_DIR") {
            Some(directory) => std::path::PathBuf::from(directory),
            None => {
                let built = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
                if !built.join("src").is_dir() {
                    return;
                }
                built
            }
        };
        sources(&workspace.join("src"), &mut files);
        for entry in std::fs::read_dir(workspace.join("crates")).unwrap() {
            sources(&entry.unwrap().path().join("src"), &mut files);
        }
        let mut names = Vec::new();
        for file in files {
            // All source guards share the explicit test-only module registry.
            if file.strip_prefix(&workspace).is_ok_and(|relative| {
                crate::test_fixtures::TEST_ONLY_SOURCES
                    .iter()
                    .any(|path| relative == std::path::Path::new(path))
            }) {
                continue;
            }
            let text = std::fs::read_to_string(&file).unwrap();
            let production = text
                .find("#[cfg(test)]\nmod tests")
                .map_or(text.as_str(), |end| &text[..end]);
            let file = file.display();
            for forbidden in ["thread::spawn(", "thread::scope(", ".scope(|"] {
                assert!(
                    !production.contains(forbidden),
                    "{file} starts a thread with {forbidden}"
                );
            }
            for line in production.lines().map(str::trim) {
                if line.starts_with("use ") && line.contains("thread") {
                    assert!(!line.contains("spawn"), "{file} imports spawn: {line}");
                }
            }
            // A call `spawn(` that is neither a method, a path (`Job::spawn(`),
            // a definition nor one of the named helpers.
            for (start, _) in production.match_indices("spawn(") {
                let before = production[..start].chars().next_back();
                let bare = !matches!(before, Some('.' | ':' | '_'))
                    && !production[..start].ends_with("fn ");
                assert!(!bare, "{file} calls a bare spawn( at byte {start}");
            }
            names.extend(
                named_thread_constructors(production)
                    .unwrap_or_else(|error| panic!("{file}: {error}")),
            );
        }
        assert!(names.len() > 5, "{names:?}");
    }

    fn named_thread_constructors(source: &str) -> Result<Vec<String>, String> {
        // Keep constructor paths inspectable. Imported Builder and renamed or
        // wildcard thread modules would conceal the path this guard checks.
        static IMPORTS: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
            regex::Regex::new(r"(?m)^\s*(?:pub(?:\([^)]*\))?\s+)?use\s+[^;]*;").unwrap()
        });
        static THREAD_ALIAS: std::sync::LazyLock<regex::Regex> =
            std::sync::LazyLock::new(|| regex::Regex::new(r"\bthread\s+as\b").unwrap());
        for import in IMPORTS.find_iter(source) {
            let compact: String = import
                .as_str()
                .chars()
                .filter(|c| !c.is_whitespace())
                .collect();
            let direct = compact.contains("thread::Builder")
                || compact.contains("thread::*")
                || THREAD_ALIAS.is_match(import.as_str());
            let grouped = compact.match_indices("thread::{").any(|(at, _)| {
                let rest = &compact[at + "thread::{".len()..];
                let group = &rest[..rest.find('}').unwrap_or(rest.len())];
                group.contains("Builder") || group.contains('*') || group.contains("selfas")
            });
            if direct || grouped {
                return Err(
                    "thread constructors must use the qualified thread::Builder path".into(),
                );
            }
        }
        // Reuse the workspace's Rust grammar instead of assigning every `.name`
        // token to the next textual `.spawn`. Only receiver-chain methods can
        // name a recognized thread constructor; argument expressions cannot.
        fn literal_name<'a>(
            source: &'a str,
            mut argument: tree_sitter::Node<'_>,
        ) -> Option<&'a str> {
            loop {
                match argument.kind() {
                    "string_literal" | "raw_string_literal" => {
                        let text = &source[argument.byte_range()];
                        let first = text.find('"')?;
                        let last = text.rfind('"')?;
                        return text.get(first + 1..last);
                    }
                    "parenthesized_expression" | "index_expression" => {
                        argument = argument.named_child(0)?;
                    }
                    // Preserve the existing leading-literal prefix check for
                    // owned names that concatenate a dynamic suffix.
                    "binary_expression" => argument = argument.child_by_field_name("left")?,
                    "call_expression" => {
                        let function = argument.child_by_field_name("function")?;
                        if function.kind() != "field_expression" {
                            return None;
                        }
                        argument = function.child_by_field_name("value")?;
                    }
                    _ => return None,
                }
            }
        }
        fn collect_name(source: &str, call: tree_sitter::Node<'_>, names: &mut Vec<String>) {
            if let Some(name) = call
                .child_by_field_name("arguments")
                .and_then(|arguments| arguments.named_child(0))
                .and_then(|argument| literal_name(source, argument))
            {
                names.push(name.to_owned());
            }
        }
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&tree_sitter_rust::LANGUAGE.into())
            .unwrap();
        let tree = parser
            .parse(source, None)
            .ok_or("could not parse thread source")?;
        let mut names = Vec::new();
        let mut cursor = tree.walk();
        'walk: loop {
            let node = cursor.node();
            // Macro bodies are token trees, not call expressions. Reuse this
            // authority on their contents so macros cannot hide constructors.
            if node.kind() == "token_tree"
                && !node
                    .parent()
                    .is_some_and(|parent| parent.kind() == "token_tree")
            {
                names.extend(
                    named_thread_constructors(&source[node.byte_range()]).map_err(|error| {
                        format!("macro token tree at byte {}: {error}", node.start_byte())
                    })?,
                );
            }
            if node.kind() == "call_expression" {
                if let Some(function) = node.child_by_field_name("function").filter(|function| {
                    matches!(function.kind(), "identifier" | "scoped_identifier")
                }) {
                    let path: String = source[function.byte_range()]
                        .chars()
                        .filter(|ch| !ch.is_whitespace())
                        .collect();
                    if matches!(
                        path.as_str(),
                        "thread::Builder::new"
                            | "std::thread::Builder::new"
                            | "::std::thread::Builder::new"
                    ) {
                        let mut receiver = node;
                        let mut named = false;
                        loop {
                            while receiver
                                .parent()
                                .is_some_and(|parent| parent.kind() == "parenthesized_expression")
                            {
                                receiver = receiver.parent().unwrap();
                            }
                            let method = receiver
                                .parent()
                                .filter(|parent| parent.kind() == "field_expression")
                                .and_then(|field| {
                                    field
                                        .parent()
                                        .filter(|call| call.kind() == "call_expression")
                                        .map(|call| (field, call))
                                });
                            let Some((field, call)) = method else {
                                return Err(format!(
                                    "thread builder without spawn at byte {}",
                                    node.start_byte()
                                ));
                            };
                            let name = field.child_by_field_name("field").unwrap();
                            match &source[name.byte_range()] {
                                "name" => {
                                    named = true;
                                    collect_name(source, call, &mut names);
                                }
                                "spawn" => {
                                    if !named {
                                        return Err(format!(
                                            "unnamed thread builder at byte {}",
                                            node.start_byte()
                                        ));
                                    }
                                    break;
                                }
                                _ => {}
                            }
                            receiver = call;
                        }
                    } else if matches!(
                        path.rsplit("::").next(),
                        Some("spawn_named" | "try_spawn_named" | "spawn_dedicated")
                    ) {
                        collect_name(source, node, &mut names);
                    }
                }
            }
            if cursor.goto_first_child() {
                continue;
            }
            while !cursor.goto_next_sibling() {
                if !cursor.goto_parent() {
                    break 'walk;
                }
            }
        }
        for name in &names {
            if !name.starts_with("ov-") {
                return Err(format!("thread name {name:?} must start with ov-"));
            }
        }
        Ok(names)
    }

    #[test]
    fn thread_constructor_guard_distinguishes_other_builders_and_rejects_aliases() {
        for source in [
            "let regex = ParserBuilder::new().build();",
            "let regex = RegexBuilder::new().build();",
            "use crate::threadassertions;",
            "use std::{thread, regex::ParserBuilder};\nlet regex = ParserBuilder::new().build();",
            "thread::Builder::new().name(\"ov-fixture\".into()).spawn(|| {});",
            "std::thread::Builder::new().name(\"ov-fixture\".into()).spawn(|| {});",
        ] {
            assert!(named_thread_constructors(source).is_ok(), "{source}");
        }
        for source in [
            "thread::Builder::new().spawn(|| {});",
            "std::thread::Builder::new().spawn(|| {});",
            "use std::thread::Builder;\nBuilder::new().spawn(|| {});",
            "use std::thread::{\nself,\nBuilder as B\n};\nB::new().spawn(|| {});",
            "use std::thread as background;\nbackground::Builder::new().spawn(|| {});",
            "use std::thread::{self as background};",
            "use std::thread::*;\nBuilder::new().spawn(|| {});",
        ] {
            assert!(named_thread_constructors(source).is_err(), "{source}");
        }
    }

    #[test]
    fn thread_name_guard_ignores_names_owned_by_other_builders() {
        for source in [
            r#"clap::Command::new("ov").name("ov peek");"#,
            r#"thread::Builder::new().name("ov-".to_owned() + suffix).spawn(|| {});"#,
            r#"assert!(clap::Command::new("ov").name("ov peek").valid());"#,
            r#"check!(thread::Builder::new().name("ov-macro".into()).spawn(|| {}));"#,
            r#"OtherBuilder::new().name("plain name").spawn(|| {});"#,
            r#"let text = ".name(\"not a thread\")";"#,
            r#"// .name("not a thread")
                thread::Builder::new().name("ov-fixture".into()).spawn(|| {});"#,
            r#"Command::new("ov").name("ov peek");
                std::thread::Builder::new().stack_size(4096)
                    .name("ov-fixture".to_owned()).spawn(|| {});"#,
            r#"thread::Builder::new()
                .name(make_name(Command::new("ov").name("ov peek")))
                .spawn(|| {});"#,
        ] {
            assert!(named_thread_constructors(source).is_ok(), "{source}");
        }
        let names = named_thread_constructors(
            r#"Command::new("ov").name("ov peek");
                thread::Builder::new().name("ov-thread".into()).spawn(|| {});
                crate::worker::spawn_named("ov-named", || {});
                try_spawn_named("ov-try", || {});
                spawn_dedicated("ov-dedicated", || {});"#,
        )
        .unwrap();
        assert_eq!(names, ["ov-thread", "ov-named", "ov-try", "ov-dedicated"]);
    }

    #[test]
    fn thread_name_guard_rejects_unnamed_or_badly_named_threads() {
        for source in [
            r#"thread::Builder::new().name("ui".into()).spawn(|| {});"#,
            r#"thread::Builder::new().name("ui".to_owned() + suffix).spawn(|| {});"#,
            r#"thread::Builder::new().name("ui"[..].to_owned()).spawn(|| {});"#,
            r#"check!(thread::Builder::new().name("ui".into()).spawn(|| {}));"#,
            r#"check!(thread::Builder::new().spawn(|| {}));"#,
            r#"std::thread::Builder::new().name(r"ui".to_owned()).spawn(|| {});"#,
            r#"Command::new("ov").name("ov-pretend");
                thread::Builder::new().spawn(|| {});"#,
            r#"thread::Builder::new()
                .stack_size(Command::new("ov").name("ov-pretend").size())
                .spawn(|| {});"#,
            r#"thread::Builder::new().spawn(|| {
                Command::new("ov").name("ov-pretend");
            });"#,
            r#"spawn_named("ui", || {});"#,
            r#"crate::worker::spawn_dedicated("ui", || {});"#,
            r#"try_spawn_named("ui", || {});"#,
        ] {
            assert!(named_thread_constructors(source).is_err(), "{source}");
        }
    }

    /// Polls `worker` until it delivers something.
    fn next_latest<R: Send + 'static, T: Send + 'static>(
        worker: &mut LatestWorker<R, T>,
    ) -> Latest<T> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(result) = worker.poll() {
                return result;
            }
            assert!(Instant::now() < deadline, "the worker delivered nothing");
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// Waits until the worker has started `generation`.
    fn wait_started<R, T>(worker: &LatestWorker<R, T>, generation: u64) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while worker.started.load(Ordering::SeqCst) != generation {
            assert!(
                Instant::now() < deadline,
                "request {generation} never started"
            );
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// Queue a request without cancelling older queued controls so the drain's
    /// newest-request preference is observable independently of cancellation.
    fn queue_uncancelled<R: Send + 'static, T>(worker: &mut LatestWorker<R, T>, request: R) -> u64 {
        let control = JobControl::new(OPEN_DEADLINE);
        let generation = control.generation;
        assert!(worker
            .requests
            .send((Arc::clone(&control), request, TraceCapture::capture()))
            .is_ok());
        worker.current = Some(control);
        worker.serial.schedule();
        generation
    }

    #[test]
    fn latest_worker_takes_the_newest_waiting_request() {
        let (callbacks, callback_ids) = mpsc::channel();
        let (first_started, first_started_rx) = mpsc::channel();
        let (last_started, last_started_rx) = mpsc::channel();
        let (release_first, release_first_rx) = mpsc::channel();
        let (release_last, release_last_rx) = mpsc::channel();
        let mut worker = LatestWorker::spawn("Latest test", move |_, value: u32| {
            assert_eq!(current_thread_name().as_deref(), Some("ov-latest-test"));
            let _ = callbacks.send(value);
            if value == 0 {
                let _ = first_started.send(());
                release_first_rx
                    .recv()
                    .map_err(|_| "first callback gate disconnected".to_owned())?;
            } else if value == 49 {
                let _ = last_started.send(());
                release_last_rx
                    .recv()
                    .map_err(|_| "last callback gate disconnected".to_owned())?;
            }
            Ok(value * 2)
        });
        let first = worker.request(0);
        first_started_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("first callback did not enter");
        let mut latest = first;
        for value in 1..50 {
            latest = queue_uncancelled(&mut worker, value);
        }
        assert!(worker.pending());
        release_first.send(()).expect("first callback gate closed");
        last_started_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("latest callback did not enter");
        wait_started(&worker, latest);
        assert_eq!(next_latest(&mut worker), Latest::Stale(0));

        release_last.send(()).expect("latest callback gate closed");
        worker.wait_finished();
        assert_eq!(next_latest(&mut worker), Latest::Current(Ok(98)));
        assert!(!worker.pending());
        assert_eq!(callback_ids.try_iter().collect::<Vec<_>>(), [0, 49]);
    }

    #[test]
    fn latest_worker_runs_requests_separated_by_completion_acknowledgements() {
        let (callbacks, callback_ids) = mpsc::channel();
        let mut worker = LatestWorker::spawn("Latest interleaved test", move |_, value: u32| {
            let _ = callbacks.send(value);
            Ok(value * 2)
        });
        for value in 0..3 {
            worker.request(value);
            worker.wait_finished();
            assert_eq!(next_latest(&mut worker), Latest::Current(Ok(value * 2)));
        }
        assert_eq!(callback_ids.try_iter().collect::<Vec<_>>(), [0, 1, 2]);
        assert!(!worker.pending());
    }

    #[test]
    fn a_request_superseded_while_running_is_shown_as_stale() {
        let mut worker = LatestWorker::spawn("Stale test", |_, value: u32| {
            thread::sleep(Duration::from_millis(30));
            Ok(value)
        });
        let first = worker.request(1);
        wait_started(&worker, first);
        let second = worker.request(2);
        assert!(second > first);
        assert_eq!(next_latest(&mut worker), Latest::Stale(1));
        assert!(worker.pending(), "the latest request is still pending");
        assert_eq!(next_latest(&mut worker), Latest::Current(Ok(2)));
        assert!(!worker.pending());
    }

    #[test]
    fn a_held_key_gets_results_while_it_is_held() {
        // A new request arrives before every load finishes. The test decides
        // when each load finishes, so no scheduler timing is involved:
        // results must arrive while requests keep coming, not only after.
        let (finish, gate) = mpsc::channel::<()>();
        let mut worker = LatestWorker::spawn("Held test", move |_, value: u32| {
            gate.recv().map_err(|error| error.to_string())?;
            Ok(value)
        });
        let mut shown = Vec::new();
        let mut running = worker.request(0);
        wait_started(&worker, running);
        for value in 1..=5 {
            let next = worker.request(value);
            // The load of `value - 1` finishes only now, with a newer
            // request already waiting.
            finish.send(()).unwrap();
            match next_latest(&mut worker) {
                Latest::Stale(stale) => shown.push(stale),
                Latest::Current(result) => panic!("latest delivered early: {result:?}"),
            }
            wait_started(&worker, next);
            running = next;
        }
        assert_eq!(shown, [0, 1, 2, 3, 4], "results shown during the run");
        assert!(worker.pending(), "load {running} still runs");
        finish.send(()).unwrap();
        assert_eq!(next_latest(&mut worker), Latest::Current(Ok(5)));
    }

    #[test]
    fn results_that_pile_up_between_polls_deliver_only_the_newest() {
        // Loads finish faster than the caller polls (a held key over small
        // files): each poll must take every result ready and deliver the
        // newest, not the oldest one per poll, which trailed the selection
        // and kept showing older previews after the run stopped.
        let (finish, gate) = mpsc::channel::<()>();
        let mut worker = LatestWorker::spawn("Pile test", move |_, value: u32| {
            gate.recv().map_err(|error| error.to_string())?;
            Ok(value)
        });
        let mut running = worker.request(0);
        wait_started(&worker, running);
        for value in 1..=3 {
            let next = worker.request(value);
            finish.send(()).unwrap();
            // The worker sent the result of `value - 1` before it started
            // `value`.
            wait_started(&worker, next);
            running = next;
        }
        assert_eq!(worker.poll(), Some(Latest::Stale(2)));
        assert_eq!(worker.poll(), None, "older results are dropped");
        // The latest result lands behind more stale ones: it alone comes out.
        let next = worker.request(4);
        finish.send(()).unwrap();
        wait_started(&worker, next);
        assert!(running < next);
        finish.send(()).unwrap();
        worker.wait_finished();
        assert_eq!(worker.poll(), Some(Latest::Current(Ok(4))));
        assert_eq!(worker.poll(), None);
    }

    #[test]
    fn a_cancelled_result_is_never_delivered() {
        let mut worker = LatestWorker::spawn("Cancel test", |_, value: u32| {
            thread::sleep(Duration::from_millis(30));
            Ok(value)
        });
        let first = worker.request(1);
        wait_started(&worker, first);
        worker.cancel();
        assert!(!worker.pending());
        worker.request(2);
        assert_eq!(next_latest(&mut worker), Latest::Current(Ok(2)));
    }

    #[test]
    fn a_superseded_load_is_cancelled_at_its_next_check() {
        let mut worker = LatestWorker::spawn("Slow test", |permit, value: u32| {
            let deadline = Instant::now() + Duration::from_secs(5);
            while value == 1 && Instant::now() < deadline {
                permit.check()?;
                thread::sleep(Duration::from_millis(1));
            }
            Ok(value)
        });
        let first = worker.request(1);
        wait_started(&worker, first);
        let started = Instant::now();
        worker.request(2);
        assert_eq!(next_latest(&mut worker), Latest::Current(Ok(2)));
        assert!(
            started.elapsed() < Duration::from_millis(100),
            "the slow load held the latest one for {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn a_normal_exit_kills_what_the_child_left_running() {
        let started = Instant::now();
        let mut command = Command::new("sh");
        // The background sleep inherits stdout and would hold the pipe open.
        command.args(["-c", "sleep 92 & echo $!"]);
        let output = run_command(
            &mut command,
            None,
            Instant::now() + Duration::from_secs(10),
            None,
            crate::worker::CapturePolicy::stdout(1024 * 1024),
            |_| true,
        )
        .unwrap();
        assert!(output.success());
        assert!(
            started.elapsed() < PIPE_GRACE,
            "waited {:?} for a pipe held by a grandchild",
            started.elapsed()
        );
        let pid: u32 = String::from_utf8_lossy(&output.stdout)
            .trim()
            .parse()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while process_exists(pid) {
            assert!(Instant::now() < deadline, "grandchild {pid} survived");
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn a_run_that_exited_before_its_deadline_is_not_labelled_timed_out() {
        use std::os::unix::process::ExitStatusExt;
        let exited = ExitStatus::from_raw(0);
        let killed = ExitStatus::from_raw(libc::SIGKILL);
        assert_eq!(
            settled(Ended::TimedOut, Some(exited)),
            Ended::Exited(exited)
        );
        assert_eq!(
            settled(Ended::Cancelled, Some(exited)),
            Ended::Exited(exited)
        );
        assert_eq!(settled(Ended::TimedOut, Some(killed)), Ended::TimedOut);
        assert_eq!(settled(Ended::Stopped, Some(exited)), Ended::Stopped);
        // End to end: a child that has finished by the time the deadline is
        // checked keeps its whole output.
        for _ in 0..20 {
            let mut command = Command::new("sh");
            command.args(["-c", "printf 'a\\0b\\0'"]);
            let start = Instant::now();
            let output = run_command(
                &mut command,
                None,
                start,
                None,
                crate::worker::CapturePolicy::stdout(1024 * 1024),
                |_| true,
            )
            .unwrap();
            if let Ended::Exited(status) = output.ended {
                assert!(status.success());
                assert_eq!(output.stdout, b"a\0b\0");
            } else {
                assert_eq!(output.ended, Ended::TimedOut);
            }
        }
    }

    #[test]
    fn running_children_are_registered_until_reaped() {
        let (pid_send, pid_receive) = mpsc::channel();
        let job = WorkerJob::spawn("Registry test", move |permit| {
            let mut command = Command::new("sh");
            command.args(["-c", "echo $$; exec sleep 30"]);
            permit
                .run_streaming(&mut command, Duration::from_secs(30), |chunk| {
                    let _ = pid_send.send(String::from_utf8_lossy(chunk).trim().to_owned());
                    true
                })
                .map_err(|error| error.to_string())?;
            Ok(())
        });
        let pid: i32 = pid_receive
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .parse()
            .unwrap();
        assert!(live_groups().contains(&pid));
        drop(job);
        let deadline = Instant::now() + Duration::from_secs(5);
        while live_groups().contains(&pid) {
            assert!(Instant::now() < deadline, "group {pid} stayed registered");
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn children_started_without_a_permit_obey_the_worker_job() {
        let (pid_send, pid_receive) = mpsc::channel();
        let job = WorkerJob::spawn("Implicit test", move |_| {
            let mut command = Command::new("sh");
            command.args(["-c", "echo $$; exec sleep 30"]);
            // As git show and delta do: no permit, no cancel flag.
            run_command(
                &mut command,
                None,
                Instant::now() + Duration::from_secs(30),
                None,
                crate::worker::CapturePolicy::stdout(1024 * 1024),
                |chunk| {
                    let _ = pid_send.send(String::from_utf8_lossy(chunk).trim().to_owned());
                    true
                },
            )
            .map(|output| output.ended)
            .map_err(|error| error.to_string())
        });
        let pid: u32 = pid_receive
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .parse()
            .unwrap();
        drop(job);
        let deadline = Instant::now() + Duration::from_secs(5);
        while process_exists(pid) {
            assert!(Instant::now() < deadline, "child {pid} outlived its job");
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn a_lone_request_runs_at_once() {
        let mut worker = LatestWorker::spawn("Quiet test", |_, value: u32| Ok(value));
        let started = Instant::now();
        worker.request(7);
        assert_eq!(next_latest(&mut worker), Latest::Current(Ok(7)));
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    /// Requests sent while a drain is finishing are never left behind, and an
    /// idle worker holds no pool thread.
    #[test]
    fn latest_worker_drains_on_the_pool_and_returns_its_thread() {
        let mut worker = LatestWorker::spawn("Drain test", |_, value: u32| Ok(value));
        for value in 0..500 {
            worker.request(value);
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                match worker.poll() {
                    Some(Latest::Current(result)) => {
                        assert_eq!(result, Ok(value));
                        break;
                    }
                    Some(Latest::Stale(_)) => panic!("one request at a time cannot be stale"),
                    None => {
                        assert!(Instant::now() < deadline, "request {value} was never run");
                        thread::yield_now();
                    }
                }
            }
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while worker.serial.running.load(Ordering::SeqCst) {
            assert!(Instant::now() < deadline, "the idle worker kept its thread");
            thread::yield_now();
        }
    }

    /// A panic after the guarded work, here in the wake-up, ends that drain
    /// but leaves the worker able to run the next request at once.
    #[test]
    fn a_panic_outside_the_work_does_not_stall_later_requests() {
        static PANICKED: AtomicBool = AtomicBool::new(false);
        fn notify() {
            if !PANICKED.swap(true, Ordering::SeqCst) {
                panic!("latest notify test panic");
            }
        }
        let mut worker =
            LatestWorker::spawn_notifying("Notify panic test", Some(notify), |_, value: u32| {
                Ok(value)
            });
        worker.request(1);
        assert_eq!(next_latest(&mut worker), Latest::Current(Ok(1)));
        let deadline = Instant::now() + Duration::from_secs(5);
        while !PANICKED.load(Ordering::SeqCst) || worker.serial.running.load(Ordering::SeqCst) {
            assert!(
                Instant::now() < deadline,
                "the panicked drain kept its flag"
            );
            thread::yield_now();
        }
        let started = Instant::now();
        worker.request(2);
        assert_eq!(next_latest(&mut worker), Latest::Current(Ok(2)));
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn latest_completion_notification_follows_result_publication() {
        static NOTIFICATIONS: AtomicU64 = AtomicU64::new(0);
        fn notify() {
            NOTIFICATIONS.fetch_add(1, Ordering::Release);
        }
        for expected in [Ok(7), Err("latest request failed".to_owned())] {
            let result = expected.clone();
            let mut worker = LatestWorker::spawn_notifying(
                "Latest notification",
                Some(notify),
                move |_, (): ()| result.clone(),
            );
            let before = NOTIFICATIONS.load(Ordering::Acquire);
            worker.request(());
            let until = Instant::now() + Duration::from_secs(5);
            while NOTIFICATIONS.load(Ordering::Acquire) == before {
                assert!(Instant::now() < until, "latest completion did not notify");
                thread::yield_now();
            }
            assert_eq!(worker.poll(), Some(Latest::Current(expected)));
            assert_eq!(NOTIFICATIONS.load(Ordering::Acquire), before + 1);
        }
    }

    #[test]
    fn completion_notification_observes_an_already_published_result() {
        for result in [
            Ok(7),
            Err("worker failed".to_owned()),
            run_guarded("Panic publication fixture", || -> Result<i32, String> {
                panic!("caught fixture panic")
            }),
            Err("Could not start worker".to_owned()),
        ] {
            let (send, receive) = ui_channel(crate::wake::WORKER_RESULTS);
            let expected = result.clone();
            let notifications = std::cell::Cell::new(0);
            assert!(publish_result(&send, result, || {
                notifications.set(notifications.get() + 1);
                assert_eq!(receive.try_recv().unwrap(), expected);
            }));
            assert_eq!(notifications.get(), 1);
        }
        let (send, receive) = ui_channel::<Result<i32, String>>(crate::wake::WORKER_RESULTS);
        drop(receive);
        let notified = std::cell::Cell::new(false);
        assert!(!publish_result(&send, Ok(1), || notified.set(true)));
        assert!(!notified.get());
    }

    #[test]
    fn explicit_deadline_notification_preserves_publication_and_owner_cancellation() {
        static NOTIFICATIONS: std::sync::atomic::AtomicUsize =
            std::sync::atomic::AtomicUsize::new(0);
        fn notify() {
            NOTIFICATIONS.fetch_add(1, Ordering::Release);
        }
        // Inject the existing notifier seam rather than signalling the test
        // process. This is the same deadline/control/publication path used by
        // spawn_waking_with_deadline, for both successful and failed work.
        for expected in [Ok(7), Err("explicit-deadline failure".to_owned())] {
            let control = JobControl::new(Duration::from_secs(11));
            let due = control.deadline;
            let result = expected.clone();
            let before = NOTIFICATIONS.load(Ordering::Acquire);
            let job = WorkerJob::spawn_notifying(
                "Explicit deadline notification",
                control,
                Some(notify),
                true,
                Some(Lane::Normal),
                move |permit| {
                    assert_eq!(permit.deadline(), due);
                    result
                },
            );
            let until = Instant::now() + Duration::from_secs(5);
            while NOTIFICATIONS.load(Ordering::Acquire) == before {
                assert!(Instant::now() < until, "completion did not notify");
                thread::yield_now();
            }
            assert_eq!(
                job.poll(),
                Some(expected),
                "notification precedes owner poll"
            );
            assert_eq!(NOTIFICATIONS.load(Ordering::Acquire), before + 1);
        }

        let control = JobControl::new(Duration::from_secs(11));
        let due = control.deadline;
        let (ready, started) = mpsc::channel();
        let (release, released) = mpsc::channel();
        let (done, stopped) = mpsc::channel();
        let before = NOTIFICATIONS.load(Ordering::Acquire);
        let job = WorkerJob::spawn_notifying(
            "Cancelled deadline notification",
            Arc::clone(&control),
            Some(notify),
            true,
            Some(Lane::Normal),
            move |permit| {
                assert_eq!(permit.deadline(), due);
                ready.send(()).unwrap();
                released.recv().unwrap();
                let result = permit.check();
                done.send(result.clone()).unwrap();
                result
            },
        );
        started.recv_timeout(Duration::from_secs(5)).unwrap();
        drop(job);
        release.send(()).unwrap();
        assert_eq!(
            stopped.recv_timeout(Duration::from_secs(5)).unwrap(),
            Err("cancelled".to_owned())
        );
        let until = Instant::now() + Duration::from_secs(5);
        while Arc::strong_count(&control) != 1 {
            assert!(Instant::now() < until, "cancelled worker did not retire");
            thread::yield_now();
        }
        assert_eq!(
            NOTIFICATIONS.load(Ordering::Acquire),
            before,
            "a cancelled owner has no receiver and must not receive a completion wake"
        );
    }

    #[test]
    fn plain_stage_publication_notifies_only_a_live_receiver_after_sending() {
        let (send, receive) = ui_channel(crate::wake::WORKER_RESULTS);
        let notifications = std::cell::Cell::new(0);
        // Reserve the channel's first block before measuring notification.
        send.send(0).unwrap();
        receive.recv().unwrap();
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            publish_result(&send, 7, || {
                notifications.set(notifications.get() + 1);
                assert_eq!(receive.try_recv().unwrap(), 7);
            });
        });
        assert_eq!(allocations, 0);
        assert_eq!(notifications.get(), 1);
        drop(receive);
        publish_result(&send, 8, || notifications.set(notifications.get() + 1));
        assert_eq!(notifications.get(), 1);
    }
}
