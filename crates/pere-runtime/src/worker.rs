//! Shared cancellable background work and bounded child processes.

use std::{
    io::{self, Read, Write},
    marker::PhantomData,
    panic::{AssertUnwindSafe, catch_unwind},
    process::{Command, ExitStatus, Stdio},
    rc::Rc,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, AtomicU64, Ordering, fence},
        mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError},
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
pub use affinity::{CpuMask, UiAffinity};

/// Startup-only capture of the independently opt-in pool placement policy.
pub fn capture_pool_affinity(enabled: bool) -> std::io::Result<()> {
    affinity::capture_pool(enabled)
}
mod ui_channel;
pub use ui_channel::{UiReceiver, UiSender, ui_channel, ui_sync_channel};

// The application's pool tests reach its internals through test hooks.
pub mod pool;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub use pool::hop_access as hop_pool;
mod terminal_session;
use pool::Lane;
#[cfg(feature = "ext")]
pub use pool::has_low_priority;
#[cfg(feature = "ext")]
pub use pool::lower_priority;
pub use pool::{current_thread_name, prewarm};
pub use terminal_session::{ReleasedTerminal, TerminalReclaim, TerminalSnapshot};

/// Proof that the UI terminal owner successfully released its active session.
/// Only the shared release boundary may call the constructor; the source guard
/// checks that protocol across production callers.
pub struct TerminalRelease {
    _private: (),
}

impl TerminalRelease {
    // A `Default` would mint a release outside its owner, which the import
    // guard forbids for `new` (only the terminal owner may call it).
    #[expect(clippy::new_without_default)]
    pub fn new() -> Self {
        Self { _private: () }
    }
}

/// How long a job may run before its permit reports the deadline.
pub const OPEN_DEADLINE: Duration = Duration::from_secs(15);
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
            && let Some(notify) = self.notify
        {
            notify();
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
                    "pere.task.name",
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

/// The worker-task attribute naming the extension whose guest code a task
/// runs: its one top-level namespace.
pub const TASK_NAMESPACE: &str = "pere.task.namespace";
/// The worker-task attribute naming the capability or command called.
pub const TASK_CALL: &str = "pere.task.call";

/// What a guest-code worker task is attributed to in the interaction
/// statistics. Both names are static: a namespace is static like the
/// segments of a [`pere_core::command_name::Namespace`], and capability and
/// command names are interned where they are registered.
#[derive(Clone, Copy, Debug)]
pub struct ExtensionTask {
    pub namespace: &'static str,
    pub call: &'static str,
}

/// Only worker closures receive this capability. Blocking loaders can require
/// it, so the event loop cannot call them by accident. It also carries the
/// job's cancellation token and deadline, which child processes started
/// through it obey. The capability is local to the worker thread: neither an
/// owned permit nor its reference can travel in a Send closure or job result.
pub struct WorkerPermit {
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

    pub fn current() -> Option<Self> {
        CURRENT_JOB.with(|job| {
            job.borrow()
                .as_ref()
                .map(|control| Self::from_control(Arc::clone(control)))
        })
    }
    /// Runs `work` on the calling thread as this permit's job, as a pool job
    /// runs: `WorkerPermit::current` and cancellation polls see this permit.
    pub fn run_as_job<T>(&self, work: impl FnOnce() -> T) -> T {
        with_job(&self.control, work)
    }
    pub fn for_test() -> Self {
        Self::from_control(JobControl::new(OPEN_DEADLINE))
    }

    /// Whether the job's handle was dropped or cancelled.
    pub fn cancelled(&self) -> bool {
        self.control.cancelled.load(Ordering::Relaxed)
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.control.deadline
    }

    /// The error a worker returns when it stops early, or `Ok` to go on.
    pub fn check(&self) -> Result<(), String> {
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
    pub fn trace_task<T>(
        &self,
        label: &'static str,
        work: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        self.trace_task_for(label, None, work)
    }

    /// [`Self::trace_task`] for guest code: the task also carries the
    /// extension and the capability or command it calls, as attributes
    /// rather than a formatted label, so nothing allocates per call.
    pub fn trace_extension_task<T>(
        &self,
        label: &'static str,
        extension: ExtensionTask,
        work: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        self.trace_task_for(label, Some(extension), work)
    }

    fn trace_task_for<T>(
        &self,
        label: &'static str,
        extension: Option<ExtensionTask>,
        work: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        self.check()?;
        let mut scope = TraceCapture::capture().install(true, label);
        if let (Some(extension), Some(_)) = (extension, &scope.span) {
            use crate::event_trace::{AttributeValue::Text, attribute};
            attribute(TASK_NAMESPACE, Text(extension.namespace));
            attribute(TASK_CALL, Text(extension.call));
        }
        let result = work();
        scope.result(&result);
        result
    }

    /// Measure one step within this worker without claiming another worker task.
    /// Stage spans preserve nesting and remain visible in detailed phase reports.
    pub fn trace_stage<T>(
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
    pub fn run(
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
    pub fn run_bounded(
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
    pub fn run_awaiting(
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
    pub fn run_terminal(
        &self,
        command: &mut Command,
        terminal: ReleasedTerminal,
        limit: Option<Duration>,
    ) -> io::Result<Ended> {
        terminal_session::run(self, command, terminal, limit)
    }

    /// A successful launcher hands its surviving descendants to the caller's
    /// declared detached policy. Cancellation/failure still owns group cleanup.
    pub fn run_detached(&self, command: &mut Command, limit: Duration) -> io::Result<Ended> {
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
    pub fn run_streaming(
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
pub enum Ended {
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
pub struct CapturePolicy {
    stdout: Option<usize>,
    stderr: usize,
}

impl CapturePolicy {
    pub const fn stdout(maximum: usize) -> Self {
        Self {
            stdout: Some(maximum),
            stderr: DIAGNOSTIC_BYTES,
        }
    }

    pub const fn streaming() -> Self {
        Self {
            stdout: None,
            stderr: DIAGNOSTIC_BYTES,
        }
    }

    pub const fn stderr(mut self, maximum: usize) -> Self {
        self.stderr = maximum;
        self
    }
}

pub struct ProcessOutput {
    pub ended: Ended,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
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
    pub fn optional(result: io::Result<Self>) -> io::Result<Option<Self>> {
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

    pub fn code(&self) -> Option<i32> {
        match self.ended {
            Ended::Exited(status) => status.code(),
            _ => None,
        }
    }

    /// Killed at its deadline.
    pub fn timed_out(&self) -> bool {
        self.ended == Ended::TimedOut
    }

    pub fn success(&self) -> bool {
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

/// Whether `group` is still owned (registered for cleanup at session end).
pub fn owns_group(group: i32) -> bool {
    live_groups().contains(&group)
}

/// Kills every owned native group or WASIX child still running. The
/// interactive session calls it when it ends, normally or by a panic, since
/// workers may still be waiting on children that would outlive the viewer.
pub fn kill_child_groups() {
    for &group in live_groups().iter() {
        #[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
        if let Some(pid) = rustix::process::Pid::from_raw(group) {
            let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
        }
        #[cfg(all(target_os = "wasi", target_vendor = "wasmer"))]
        // SAFETY: WASIX requires libc here; the registered PID cannot be reused.
        unsafe {
            libc::kill(group, libc::SIGKILL);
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

    /// Inspect exit without reaping, keeping the group ID reserved.
    fn leader_status(&self) -> Option<rustix::process::WaitIdStatus> {
        let child = self.0.as_ref()?;
        let pid = i32::try_from(child.id())
            .ok()
            .and_then(rustix::process::Pid::from_raw)?;
        rustix::process::waitid(
            rustix::process::WaitId::Pid(pid),
            rustix::process::WaitIdOptions::EXITED
                | rustix::process::WaitIdOptions::NOHANG
                | rustix::process::WaitIdOptions::NOWAIT,
        )
        .ok()
        .flatten()
    }

    fn leader_exited(&self) -> bool {
        self.0.is_none() || self.leader_status().is_some()
    }

    fn leader_succeeded(&self) -> bool {
        self.leader_status()
            .is_some_and(|status| status.exit_status() == Some(0))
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

    /// Returns true when the stop probe confirms an intervening leader exit.
    fn continue_if_stopped(&self) -> io::Result<bool> {
        let Some(child) = &self.0 else {
            return Ok(false);
        };
        let Some(pid) = i32::try_from(child.id())
            .ok()
            .and_then(rustix::process::Pid::from_raw)
        else {
            return Ok(false);
        };
        // STOPPED consumes only stop notifications, leaving exit waitable.
        match rustix::process::waitid(
            rustix::process::WaitId::Pid(pid),
            rustix::process::WaitIdOptions::STOPPED | rustix::process::WaitIdOptions::NOHANG,
        ) {
            Ok(Some(_)) => {
                if let Err(error) =
                    rustix::process::kill_process_group(pid, rustix::process::Signal::CONT)
                    && error != rustix::io::Errno::SRCH
                {
                    return Err(error.into());
                }
            }
            Err(error) if error == rustix::io::Errno::CHILD && self.leader_status().is_some() => {
                return Ok(true);
            }
            Err(error) if error != rustix::io::Errno::INTR => return Err(error.into()),
            _ => {}
        }
        Ok(false)
    }

    /// Kills whatever is left of the group, the leader included, then reaps
    /// the leader and returns its exit status. Processes the child left in
    /// the background die with it, so none can keep an output pipe open.
    fn finish(&mut self) -> Option<ExitStatus> {
        let mut child = self.0.take()?;
        if let Ok(pid) = i32::try_from(child.id()) {
            let mut groups = live_groups();
            groups.retain(|group| *group != pid);
            // The unreaped leader keeps this group ID reserved.
            if let Some(pid) = rustix::process::Pid::from_raw(pid) {
                let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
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
        if continue_stopped && child.continue_if_stopped()? {
            continue;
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
pub struct ServiceChild {
    /// Held for its drop, which kills the group.
    _child: OwnedChild,
}

impl ServiceChild {
    /// Starts `command` with piped standard input and output and discarded
    /// standard error, returning the child and its two pipes.
    pub fn spawn(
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

/// The prefix every viewer thread name starts with.
const THREAD_PREFIX: &str = "pere-";

/// Thread names are `pere-` and the label in kebab case, so a panic report or
/// `top -H` names the job.
pub fn thread_name(label: &str) -> String {
    let mut name = String::with_capacity(THREAD_PREFIX.len() + label.len());
    normalized_thread_name(label, |byte| name.push(byte as char));
    name
}

/// Emits the shared normalized name without requiring an owned result.
fn normalized_thread_name(label: &str, mut emit: impl FnMut(u8)) {
    THREAD_PREFIX.bytes().for_each(&mut emit);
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
pub fn thread_name_prefix(label: &str, output: &mut [u8]) -> usize {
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
/// `name` (`pere-…`) while it runs. Every thread the viewer starts has a name,
/// so panic reports and `top -H` identify it. Work with a result or a
/// cancellation token uses [`WorkerJob`] instead.
pub fn spawn_named(name: &'static str, work: impl FnOnce() + Send + 'static) {
    try_spawn_named(name, work)
        .unwrap_or_else(|error| panic!("could not start thread {name}: {error}"));
}

/// [`spawn_named`] for a caller that falls back when no thread can start;
/// `work` is then dropped unrun.
pub fn try_spawn_named(name: &'static str, work: impl FnOnce() + Send + 'static) -> io::Result<()> {
    submit_named(Lane::Normal, name, work)
}

fn submit_named(
    lane: Lane,
    name: &'static str,
    work: impl FnOnce() + Send + 'static,
) -> io::Result<()> {
    let notification = crate::wake::NotificationContext::capture();
    let startup_context = notification.startup_audit_context();
    pool::submit(
        lane,
        Box::new(move || {
            let _notification = notification.install();
            let _name = pool::job_name(pool::JobTag::Thread(name));
            work();
        }),
        startup_context,
    )
}

/// Restore the placement inherited by the UI before it narrowed its mask.
pub fn restore_startup_affinity() {
    if let Some(startup) = pool::startup_affinity() {
        startup.restore();
    }
}

/// Register only the raw placement syscall in the child, keeping the parent
/// UI mask unchanged and avoiding allocation or locks between fork and exec.
pub fn restore_child_affinity(command: &mut Command) {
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

/// Starts a thread of its own named `name` (`pere-…`), for work that lives as
/// long as something the session keeps, such as the reader of a language
/// server connection. A pool thread would stay taken for that whole time.
pub fn spawn_dedicated(name: &str, work: impl FnOnce() + Send + 'static) {
    let notification = crate::wake::NotificationContext::capture();
    thread::Builder::new()
        .name(name.to_owned())
        .spawn(move || {
            let _notification = notification.install();
            restore_startup_affinity();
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
    if let Some(maximum) = maximum
        && into.capacity() - into.len() < chunk.len()
    {
        let needed = into.len() + chunk.len();
        let capacity = needed.max(into.capacity().saturating_mul(2)).min(maximum);
        into.reserve_exact(capacity - into.len());
    }
    into.extend_from_slice(chunk);
}

/// The environment variables that name a repository, its work tree, index or
/// object store. Git exports them to hooks and `rebase --exec` commands.
const GIT_REPOSITORY_VARIABLES: [&str; 9] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
    "GIT_PREFIX",
    "GIT_NAMESPACE",
    "GIT_QUARANTINE_PATH",
];

/// A `git` command that selects its repository from its arguments and working
/// directory alone: the repository variables an enclosing git hook or
/// `rebase --exec` exported are removed, so `git -C DIR` never reads or writes
/// another repository. `GIT_CEILING_DIRECTORIES` stays: it only stops upward
/// discovery and names no repository. Every `git` start in the program and
/// its tests goes through this function (a guard test enforces it).
pub fn git_command() -> Command {
    let mut command = Command::new("git");
    for variable in GIT_REPOSITORY_VARIABLES {
        command.env_remove(variable);
    }
    command
}

/// Runs `command` with piped output and enforces `deadline` and `cancel`
/// in-process. Native children own groups; WASIX admits only packaged rg
/// without subprocess integrations, and owns that one process.
/// `input`, when given, is written to the child's standard input from a
/// separate thread, so a child that fills its output pipe cannot deadlock.
/// Output written before a deadline or cancellation is kept.
pub fn run_command(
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
            "pere-pipe-stdout",
            pipe,
            policy.stdout,
            Arc::clone(&stdout_state),
            false,
        )
    });
    let stderr = spawned.stderr.take().map(|pipe| {
        spawn_pipe_reader(
            "pere-pipe-stderr",
            pipe,
            Some(policy.stderr),
            Arc::clone(&stderr_state),
            true,
        )
    });
    if let (Some(input), Some(mut pipe)) = (input, spawned.stdin.take()) {
        submit_named(Lane::Io, "pere-pipe-stdin", move || {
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
    if !matches!(ended, Ended::Stopped | Ended::Cancelled)
        && let Some(receive) = &stdout
    {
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
pub struct WorkerJob<T> {
    result: UiReceiver<Result<T, String>>,
    control: Arc<JobControl>,
    label: &'static str,
}

thread_local! {
    static FAIL_NEXT_START: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

impl<T: Send + 'static> WorkerJob<T> {
    pub fn fail_next_start_for_test() {
        FAIL_NEXT_START.set(true);
    }

    pub fn initiating_context(&self) -> Option<crate::event_trace::Context> {
        self.control.initiating_context
    }

    pub fn expired_for_test() -> (Self, UiSender<Result<T, String>>) {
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
    pub fn finished(&self) -> bool {
        Arc::strong_count(&self.control) == 1
    }

    pub fn spawn(
        label: &'static str,
        work: impl FnOnce(&WorkerPermit) -> Result<T, String> + Send + 'static,
    ) -> Self {
        Self::spawn_with_deadline(label, OPEN_DEADLINE, work)
    }

    /// Retain the owner's completion hook in addition to the mandatory
    /// result-channel notification shared by all workers.
    pub fn spawn_waking(
        label: &'static str,
        work: impl FnOnce(&WorkerPermit) -> Result<T, String> + Send + 'static,
    ) -> Self {
        Self::spawn_waking_with(label, crate::wake::result_ready, work)
    }

    /// Publish completion before calling an owner-selected notifier.
    pub fn spawn_waking_with(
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
    pub fn spawn_waking_with_deadline(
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

    pub fn spawn_with_deadline(
        label: &'static str,
        limit: Duration,
        work: impl FnOnce(&WorkerPermit) -> Result<T, String> + Send + 'static,
    ) -> Self {
        Self::spawn_control(label, JobControl::new(limit), Some(Lane::Normal), work)
    }

    /// Like [`WorkerJob::spawn`], at a lowered CPU priority, so the work
    /// yields to the input loop and to the jobs a frame waits for. It runs
    /// on pool threads kept for such work.
    pub fn spawn_low_priority(
        label: &'static str,
        work: impl FnOnce(&WorkerPermit) -> Result<T, String> + Send + 'static,
    ) -> Self {
        Self::spawn_control(label, JobControl::new(OPEN_DEADLINE), Some(Lane::Low), work)
    }

    /// Low-priority work with an owner-selected post-publication wake.
    pub fn spawn_low_priority_waking_with(
        label: &'static str,
        notify: fn(),
        work: impl FnOnce(&WorkerPermit) -> Result<T, String> + Send + 'static,
    ) -> Self {
        Self::spawn_notifying(
            label,
            JobControl::new(OPEN_DEADLINE),
            Some(notify),
            true,
            Some(Lane::Low),
            work,
        )
    }

    /// Persistent service lifetime belongs to its owner. Individual operations
    /// still impose their own deadline; dropping this handle cancels the pump.
    pub fn spawn_service(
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
    pub fn spawn_service_waking(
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
    pub fn spawn_observer(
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

    pub fn spawn_waking_observed_for_test(
        label: &'static str,
        published: impl FnOnce() + Send + 'static,
        work: impl FnOnce(&WorkerPermit) -> Result<T, String> + Send + 'static,
    ) -> Self {
        Self::spawn_notifying_inner(
            label,
            JobControl::new(OPEN_DEADLINE),
            Some(crate::wake::result_ready),
            true,
            Some(Lane::Normal),
            Some(Box::new(published)),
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
        Self::spawn_notifying_inner(label, control, notify, trace_task, lane, None, work)
    }

    fn spawn_notifying_inner(
        label: &'static str,
        control: Arc<JobControl>,
        notify: Option<fn()>,
        trace_task: bool,
        lane: Option<Lane>,
        published: Option<Box<dyn FnOnce() + Send>>,
        work: impl FnOnce(&WorkerPermit) -> Result<T, String> + Send + 'static,
    ) -> Self {
        let worker_control = Arc::clone(&control);
        let (send, mut result) = ui_channel(crate::wake::WORKER_RESULTS);
        let trace = TraceCapture::capture();
        let startup_context = trace.notification.startup_audit_context();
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
                if let Some(published) = published {
                    published();
                }
                if let Some(notify) = notify {
                    notify();
                }
            });
            drop(scope);
            crate::event_trace::flush();
        };
        let start = || match lane {
            Some(lane) => pool::submit(lane, Box::new(job), startup_context),
            None => thread::Builder::new()
                .name(thread_name(label))
                .spawn(move || {
                    let _notification = startup_context.map(|context| (*context).install());
                    restore_startup_affinity();
                    job();
                })
                .map(drop),
        };
        let spawned = if FAIL_NEXT_START.get() {
            FAIL_NEXT_START.set(false);
            drop(start);
            Err(io::Error::other("scripted start failure"))
        } else {
            start()
        };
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
pub fn publish_result<T>(send: &UiSender<T>, result: T, notify: impl FnOnce()) -> bool {
    send.publish_with(result, notify).is_ok()
}

impl<T> WorkerJob<T> {
    /// When an unfinished result becomes a timeout at the owner poll.
    pub fn result_deadline(&self) -> Option<Instant> {
        self.control.deadline.map(|due| due + DEADLINE_GRACE)
    }

    /// Publication/producer-end facts are never cleared by probes. An owner
    /// retires its handle only after actually taking or retiring the result.
    pub fn result_ready(&self) -> bool {
        self.control.result_ready.load(Ordering::Acquire)
            || self.control.producer_ended.load(Ordering::Acquire)
            || self
                .result_deadline()
                .is_some_and(|due| Instant::now() >= due)
    }

    /// Cancel work while retaining its receiver and any queued result. Owners
    /// can move the job to a worker before disposing potentially large payloads.
    pub fn cancel(&self) {
        self.control.cancel();
    }

    /// Block on publication while leaving the result for the ordinary owner poll.
    pub fn wait_ready(&mut self) {
        let result = self.wait_result();
        let (send, receive) = ui_channel(crate::wake::WORKER_RESULTS);
        assert!(send.send(result).is_ok());
        self.result = receive;
    }

    pub fn wait_result(&self) -> Result<T, String> {
        self.result
            .recv()
            .unwrap_or_else(|_| Err(format!("{} worker stopped", self.label)))
    }

    pub fn poll(&self) -> Option<Result<T, String>> {
        self.poll_clock(Instant::now)
    }

    pub fn poll_at_for_test(&self, now: Instant) -> Option<Result<T, String>> {
        self.poll_clock(|| now)
    }

    fn poll_clock(&self, now: impl FnOnce() -> Instant) -> Option<Result<T, String>> {
        match self.result.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Disconnected) => Some(Err(format!("{} worker stopped", self.label))),
            Err(TryRecvError::Empty) if self.result_deadline().is_some_and(|due| now() >= due) => {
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
pub struct ResultProgress(AtomicU64);
impl ResultProgress {
    pub const fn new() -> Self {
        Self(AtomicU64::new(0))
    }
    pub fn commit(&self, sequence: u64) {
        self.0.store(sequence, Ordering::Release);
    }
    pub fn committed(&self) -> u64 {
        self.0.load(Ordering::Acquire)
    }
    pub fn ready_after(&self, consumed: u64) -> bool {
        let distance = self.committed().wrapping_sub(consumed);
        distance != 0 && distance < (1 << 63)
    }
}
pub struct Published<T> {
    pub sequence: u64,
    pub value: T,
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
pub struct LatestWorker<R, T> {
    requests: Sender<Request<R>>,
    serial: Arc<Serial>,
    results: UiReceiver<Published<(u64, Result<T, String>)>>,
    progress: Arc<ResultProgress>,
    consumed: u64,
    observation: Option<Arc<LatestObservation>>,
    requested_context: Option<crate::event_trace::Context>,
    current: Option<Arc<JobControl>>,
    /// The newest generation delivered, so an older result never replaces
    /// a newer one.
    delivered: u64,
    label: &'static str,
}

#[derive(Default)]
struct LatestObservation {
    started: AtomicU64,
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
    fn schedule(self: &Arc<Self>, startup_context: Option<Box<crate::wake::NotificationContext>>) {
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
            startup_context,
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
pub enum Latest<T> {
    /// The result of the latest request; nothing is pending any more.
    Current(Result<T, String>),
    /// A successful result of a request a newer one replaced while it ran;
    /// the latest request is still pending.
    Stale(T),
}

impl<R: Send + 'static, T: Send + 'static> LatestWorker<R, T> {
    pub fn spawn(
        label: &'static str,
        work: impl Fn(&WorkerPermit, R) -> Result<T, String> + Send + 'static,
    ) -> Self {
        Self::spawn_notifying(label, None, work)
    }

    /// Retain the foreground owner's completion hook. Both factories publish
    /// their result through the shared notifying channel.
    pub fn spawn_waking(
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
        let observation = send_results
            .workers_observed()
            .then(|| Arc::new(LatestObservation::default()));
        let worker_observation = observation.clone();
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
            if let Some(observation) = &worker_observation {
                observation
                    .started
                    .store(control.generation, Ordering::SeqCst);
            }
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
            observation,
            requested_context: None,
            current: None,
            delivered: 0,
            label,
        }
    }

    /// The context the latest request captured, even once its result is taken.
    pub fn requested_context(&self) -> Option<crate::event_trace::Context> {
        self.requested_context
    }

    /// Makes `request` the latest one and returns its generation. The one
    /// before it is cancelled, waiting or running (see the type).
    pub fn request(&mut self, request: R) -> u64 {
        if let Some(previous) = self.current.take() {
            previous.cancel();
        }
        let control = JobControl::new(OPEN_DEADLINE);
        let generation = control.generation;
        if self.observation.is_some() {
            self.requested_context = control.initiating_context;
        }
        let trace = TraceCapture::capture();
        let startup_context = trace.notification.startup_audit_context();
        let _ = self.requests.send((Arc::clone(&control), request, trace));
        self.serial.schedule(startup_context);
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
    pub fn poll(&mut self) -> Option<Latest<T>> {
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
    pub fn result_ready(&self) -> bool {
        self.current.is_some() && self.progress.ready_after(self.consumed)
    }

    pub fn pending(&self) -> bool {
        self.current.is_some()
    }

    /// Waits until the worker has sent the latest request's result.
    pub fn wait_finished(&self) {
        let Some(current) = &self.current else {
            return;
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        while Arc::strong_count(current) != 1 {
            assert!(
                Instant::now() < deadline,
                "the latest request never finished"
            );
            thread::sleep(Duration::from_millis(1));
        }
        assert!(
            self.result_ready(),
            "the latest worker stopped before publication"
        );
    }

    /// Cancels the latest request; no result older than it is delivered,
    /// even one that is already on its way.
    pub fn cancel(&mut self) {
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
mod tests;
