//! Keep fallible source loading and external preview tools off the UI thread.

use super::{display_home_path, navigation::Opened, FileLink, SourceMark, SourceView};
use crate::mode::MajorMode;
use std::{
    io::{self, Read, Write},
    os::unix::process::CommandExt,
    panic::{catch_unwind, AssertUnwindSafe},
    process::{Child, Command, ExitStatus, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError},
        Arc, Mutex, PoisonError,
    },
    thread,
    time::{Duration, Instant},
};

/// How long a job may run before its permit reports the deadline.
pub(super) const OPEN_DEADLINE: Duration = Duration::from_secs(15);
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

/// A file opening off the UI thread for a followed link: a source view, a
/// document buffer or a link's resolved target, as [`Opened`] says.
pub(super) struct OpenJob {
    inner: WorkerJob<Opened>,
    target: String,
}

/// State a job handle shares with its worker: the cancellation token, the
/// job's generation and its deadline.
struct JobControl {
    cancelled: AtomicBool,
    generation: u64,
    deadline: Instant,
}

impl JobControl {
    fn new(limit: Duration) -> Arc<Self> {
        Arc::new(Self {
            cancelled: AtomicBool::new(false),
            generation: NEXT_GENERATION.fetch_add(1, Ordering::Relaxed),
            deadline: Instant::now() + limit,
        })
    }

    fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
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

/// Only worker closures receive this capability. Blocking loaders can require
/// it, so the event loop cannot call them by accident. It also carries the
/// job's cancellation token and deadline, which child processes started
/// through it obey.
pub(super) struct WorkerPermit {
    control: Arc<JobControl>,
}

impl WorkerPermit {
    #[cfg(test)]
    pub(super) fn for_test() -> Self {
        Self {
            control: JobControl::new(OPEN_DEADLINE),
        }
    }

    /// Whether the job's handle was dropped or cancelled.
    pub(super) fn cancelled(&self) -> bool {
        self.control.cancelled.load(Ordering::Relaxed)
    }

    pub(super) fn deadline(&self) -> Instant {
        self.control.deadline
    }

    /// The error a worker returns when it stops early, or `Ok` to go on.
    pub(super) fn check(&self) -> Result<(), String> {
        if self.cancelled() {
            Err("cancelled".to_owned())
        } else if Instant::now() >= self.control.deadline {
            Err("timed out".to_owned())
        } else {
            Ok(())
        }
    }

    /// Runs `command` to completion, or until `limit`, the job's deadline or
    /// its cancellation, whichever comes first. The child is killed and
    /// reaped in every case.
    pub(super) fn run(&self, command: &mut Command, limit: Duration) -> io::Result<ProcessOutput> {
        self.run_streaming(command, limit, |_| true)
    }

    /// Like [`WorkerPermit::run`], passing each chunk of standard output to
    /// `on_output` as it arrives. The child is stopped when it returns false.
    pub(super) fn run_streaming(
        &self,
        command: &mut Command,
        limit: Duration,
        on_output: impl FnMut(&[u8]) -> bool,
    ) -> io::Result<ProcessOutput> {
        let deadline = (Instant::now() + limit).min(self.control.deadline);
        run_command(
            command,
            None,
            deadline,
            Some(&self.control.cancelled),
            on_output,
        )
    }
}

/// How a child process run by [`run_command`] ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Ended {
    Exited(ExitStatus),
    /// Killed at its deadline; the output is what it wrote until then.
    TimedOut,
    /// Killed because its job was cancelled.
    Cancelled,
    /// Killed because the output callback asked it to stop.
    Stopped,
}

pub(crate) struct ProcessOutput {
    pub(super) ended: Ended,
    pub(crate) stdout: Vec<u8>,
    pub(crate) stderr: Vec<u8>,
}

impl ProcessOutput {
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
struct OwnedChild(Option<Child>);

/// Process group IDs of every child that is running or not yet reaped, so
/// the session can kill them all when it ends while workers still run.
static LIVE_GROUPS: Mutex<Vec<i32>> = Mutex::new(Vec::new());

fn live_groups() -> std::sync::MutexGuard<'static, Vec<i32>> {
    LIVE_GROUPS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Kills every child process group still running. The interactive session
/// calls it when it ends, normally or by a panic, since detached workers may
/// still be waiting on children that would otherwise outlive the viewer.
pub(super) fn kill_child_groups() {
    for &group in live_groups().iter() {
        // SAFETY: `kill` has no memory-safety preconditions. A registered
        // group's leader is not reaped until it leaves the registry, under
        // this lock, so the group ID cannot have been reused.
        unsafe {
            libc::kill(-group, libc::SIGKILL);
        }
    }
}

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

impl Drop for OwnedChild {
    fn drop(&mut self) {
        self.finish();
    }
}

/// Thread names are `ov-` and the label in kebab case, so a panic report or
/// `top -H` names the job.
pub(super) fn thread_name(label: &str) -> String {
    let mut name = String::with_capacity(label.len() + 3);
    name.push_str("ov-");
    for ch in label.chars() {
        if ch.is_ascii_alphanumeric() {
            name.push(ch.to_ascii_lowercase());
        } else if !name.ends_with('-') {
            name.push('-');
        }
    }
    name
}

/// Starts a detached background thread named `name` (`ov-…`). Every thread
/// the viewer starts has a name, so panic reports and `top -H` identify it.
pub(super) fn spawn_named(name: &str, work: impl FnOnce() + Send + 'static) {
    thread::Builder::new()
        .name(name.to_owned())
        .spawn(work)
        .unwrap_or_else(|error| panic!("could not start thread {name}: {error}"));
}

fn spawn_pipe_reader(
    name: &str,
    mut pipe: impl Read + Send + 'static,
) -> io::Result<Receiver<Vec<u8>>> {
    let (send, receive) = mpsc::channel();
    thread::Builder::new()
        .name(name.to_owned())
        .spawn(move || {
            let mut buffer = vec![0; 64 * 1024];
            loop {
                match pipe.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(read) => {
                        if send.send(buffer[..read].to_vec()).is_err() {
                            break;
                        }
                    }
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                    Err(_) => break,
                }
            }
        })?;
    Ok(receive)
}

/// Collects what a pipe reader still has, waiting at most until `until`.
fn drain_pipe(receive: &Receiver<Vec<u8>>, into: &mut Vec<u8>, until: Instant) {
    while let Ok(chunk) = receive.recv_timeout(until.saturating_duration_since(Instant::now())) {
        into.extend_from_slice(&chunk);
    }
}

/// Runs `command` with piped output in its own process group and enforces
/// `deadline` and `cancel` in-process, so no external `timeout` is needed.
/// `input`, when given, is written to the child's standard input from a
/// separate thread, so a child that fills its output pipe cannot deadlock.
/// Output written before a deadline or cancellation is kept.
pub(crate) fn run_command(
    command: &mut Command,
    input: Option<Arc<Vec<u8>>>,
    deadline: Instant,
    cancel: Option<&AtomicBool>,
    mut on_output: impl FnMut(&[u8]) -> bool,
) -> io::Result<ProcessOutput> {
    // On a worker thread the job's own token and deadline apply as well.
    let job = CURRENT_JOB.with(|job| job.borrow().clone());
    let deadline = job
        .as_ref()
        .map_or(deadline, |job| deadline.min(job.deadline));
    let cancelled = || {
        cancel.is_some_and(|cancel| cancel.load(Ordering::Relaxed))
            || job
                .as_ref()
                .is_some_and(|job| job.cancelled.load(Ordering::Relaxed))
    };
    command
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    let mut child = OwnedChild::new(command.spawn()?);
    let spawned = child.0.as_mut().expect("child was just spawned");
    let stdout = spawned
        .stdout
        .take()
        .map(|pipe| spawn_pipe_reader("ov-pipe-stdout", pipe));
    let stderr = spawned
        .stderr
        .take()
        .map(|pipe| spawn_pipe_reader("ov-pipe-stderr", pipe));
    if let (Some(input), Some(mut pipe)) = (input, spawned.stdin.take()) {
        thread::Builder::new()
            .name("ov-pipe-stdin".to_owned())
            .spawn(move || {
                // A child that exits early closes the pipe; that is its answer.
                let _ = pipe.write_all(&input);
            })?;
    }
    let stdout = stdout.transpose()?;
    let stderr = stderr.transpose()?;
    let mut output = Vec::new();
    let mut stdout_open = stdout.is_some();
    let mut exited: Option<(ExitStatus, Instant)> = None;
    let ended = loop {
        if exited.is_none() && child.leader_exited() {
            // Kill what the child left behind before reaping it, while the
            // group ID is still reserved; the pipes then close at once.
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
        } else if cancelled() || Instant::now() >= deadline {
            // An exit that came first wins: look again before stopping it.
            if child.leader_exited() {
                continue;
            }
            break if Instant::now() >= deadline {
                Ended::TimedOut
            } else {
                Ended::Cancelled
            };
        }
        match stdout.as_ref().filter(|_| stdout_open) {
            Some(receive) => match receive.recv_timeout(CHILD_POLL) {
                Ok(chunk) => {
                    output.extend_from_slice(&chunk);
                    if !on_output(&chunk) {
                        break Ended::Stopped;
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => stdout_open = false,
            },
            None => thread::sleep(CHILD_POLL),
        }
    };
    let ended = settled(ended, child.finish());
    let grace = Instant::now() + PIPE_GRACE;
    if !matches!(ended, Ended::Stopped | Ended::Cancelled) {
        if let Some(receive) = &stdout {
            drain_pipe(receive, &mut output, grace);
        }
    }
    let mut errors = Vec::new();
    if let Some(receive) = &stderr {
        drain_pipe(receive, &mut errors, grace);
    }
    Ok(ProcessOutput {
        ended,
        stdout: output,
        stderr: errors,
    })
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
            super::panic_report::take_thread_notice().unwrap_or_else(|| {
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

/// A background job with its own named thread. Dropping or cancelling the
/// handle sets the job's cancellation token, which stops any child process
/// the worker runs through its [`WorkerPermit`] and lets long workers return
/// early. The UI stops waiting shortly after the job's deadline.
pub(super) struct WorkerJob<T> {
    result: Receiver<Result<T, String>>,
    control: Arc<JobControl>,
    label: &'static str,
}

impl<T: Send + 'static> WorkerJob<T> {
    pub(super) fn spawn(
        label: &'static str,
        work: impl FnOnce(&WorkerPermit) -> Result<T, String> + Send + 'static,
    ) -> Self {
        Self::spawn_with_deadline(label, OPEN_DEADLINE, work)
    }

    pub(super) fn spawn_with_deadline(
        label: &'static str,
        limit: Duration,
        work: impl FnOnce(&WorkerPermit) -> Result<T, String> + Send + 'static,
    ) -> Self {
        let control = JobControl::new(limit);
        let permit = WorkerPermit {
            control: Arc::clone(&control),
        };
        let (send, mut result) = mpsc::channel();
        let spawned = thread::Builder::new()
            .name(thread_name(label))
            .spawn(move || {
                let result = with_job(&permit.control, || run_guarded(label, || work(&permit)));
                let _ = send.send(result);
            });
        if let Err(error) = spawned {
            let (send, failed) = mpsc::channel();
            let _ = send.send(Err(format!("Could not start {label} worker: {error}")));
            result = failed;
        }
        Self {
            result,
            control,
            label,
        }
    }
}

impl<T> WorkerJob<T> {
    #[cfg(test)]
    pub(super) fn wait_result(&self) -> Result<T, String> {
        self.result
            .recv()
            .unwrap_or_else(|_| Err(format!("{} worker stopped", self.label)))
    }

    pub(super) fn poll(&self) -> Option<Result<T, String>> {
        match self.result.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Disconnected) => Some(Err(format!("{} worker stopped", self.label))),
            Err(TryRecvError::Empty)
                if Instant::now() >= self.control.deadline + DEADLINE_GRACE =>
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

/// A request and the job control that cancels it.
type Request<R> = (Arc<JobControl>, R);

/// One named worker thread for requests where the latest one matters most,
/// such as the preview of the selected picker candidate. The worker runs
/// one request at a time and always takes the newest one waiting, so
/// requests a newer one replaced before they started never run. A newer
/// request cancels the one running, which stops at its next check of the
/// cancellation token; a result that was already finished is still
/// delivered, marked stale, for the caller to show or drop. There is no
/// debounce and no grace period.
pub(super) struct LatestWorker<R, T> {
    requests: Sender<Request<R>>,
    results: Receiver<(u64, Result<T, String>)>,
    /// The generation the worker last started, which tests wait on.
    #[cfg(test)]
    started: Arc<AtomicU64>,
    /// The generation whose result the worker last sent, which tests wait
    /// on.
    #[cfg(test)]
    finished: Arc<AtomicU64>,
    current: Option<Arc<JobControl>>,
    /// The newest generation delivered, so an older result never replaces
    /// a newer one.
    delivered: u64,
    label: &'static str,
}

/// A result from [`LatestWorker::poll`].
#[derive(Debug, PartialEq)]
pub(super) enum Latest<T> {
    /// The result of the latest request; nothing is pending any more.
    Current(Result<T, String>),
    /// A successful result of a request a newer one replaced while it ran;
    /// the latest request is still pending.
    Stale(T),
}

impl<R: Send + 'static, T: Send + 'static> LatestWorker<R, T> {
    pub(super) fn spawn(
        label: &'static str,
        work: impl Fn(&WorkerPermit, R) -> Result<T, String> + Send + 'static,
    ) -> Self {
        let (requests, receive_requests) = mpsc::channel::<Request<R>>();
        let (send_results, results) = mpsc::channel();
        let started = Arc::new(AtomicU64::new(0));
        let worker_started = Arc::clone(&started);
        let finished = Arc::new(AtomicU64::new(0));
        let worker_finished = Arc::clone(&finished);
        // A failed spawn drops both channel ends, and `poll` reports it.
        let _ = thread::Builder::new()
            .name(thread_name(label))
            .spawn(move || {
                while let Ok(mut next) = receive_requests.recv() {
                    while let Ok(newer) = receive_requests.try_recv() {
                        next = newer;
                    }
                    let (control, request) = next;
                    // Publish the start (tests wait on it), then skip a
                    // request cancelled while it waited.
                    worker_started.store(control.generation, Ordering::SeqCst);
                    if control.cancelled.load(Ordering::SeqCst) {
                        continue;
                    }
                    let permit = WorkerPermit {
                        control: Arc::clone(&control),
                    };
                    let result =
                        with_job(&control, || run_guarded(label, || work(&permit, request)));
                    if send_results.send((control.generation, result)).is_err() {
                        return;
                    }
                    worker_finished.store(control.generation, Ordering::SeqCst);
                }
            });
        Self {
            requests,
            results,
            #[cfg(test)]
            started,
            #[cfg(test)]
            finished,
            current: None,
            delivered: 0,
            label,
        }
    }

    /// Makes `request` the latest one and returns its generation. The one
    /// before it is cancelled, waiting or running (see the type).
    pub(super) fn request(&mut self, request: R) -> u64 {
        if let Some(previous) = self.current.take() {
            previous.cancel();
        }
        let control = JobControl::new(OPEN_DEADLINE);
        let generation = control.generation;
        let _ = self.requests.send((Arc::clone(&control), request));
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
    pub(super) fn poll(&mut self) -> Option<Latest<T>> {
        let current = self.current.as_ref()?;
        let mut newest_stale = None;
        loop {
            match self.results.try_recv() {
                Ok((generation, result)) if generation == current.generation => {
                    self.current = None;
                    self.delivered = generation;
                    return Some(Latest::Current(result));
                }
                Ok((generation, result)) => {
                    if generation <= self.delivered {
                        continue;
                    }
                    if let Ok(value) = result {
                        self.delivered = generation;
                        newest_stale = Some(value);
                    }
                }
                Err(TryRecvError::Empty) => {
                    if let Some(value) = newest_stale {
                        return Some(Latest::Stale(value));
                    }
                    if Instant::now() < current.deadline + DEADLINE_GRACE {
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
    pub(super) fn pending(&self) -> bool {
        self.current.is_some()
    }

    /// Waits until the worker has sent the latest request's result.
    #[cfg(test)]
    pub(super) fn wait_finished(&self) {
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
    pub(super) fn cancel(&mut self) {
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

impl OpenJob {
    /// Run `work` on a worker named `label`, for the file or link shown as
    /// `target` in the statuses.
    pub(super) fn spawn(
        target: String,
        label: &'static str,
        work: impl FnOnce(&WorkerPermit) -> Result<Opened, String> + Send + 'static,
    ) -> Self {
        Self {
            inner: WorkerJob::spawn(label, work),
            target,
        }
    }

    pub(super) fn start(link: FileLink, width: usize, height: usize) -> Self {
        Self::spawn(
            display_home_path(&link.path),
            "Source preview",
            move |permit| {
                let mut view =
                    SourceView::open(&link, width, height).map_err(|error| error.to_string())?;
                view.wait_for_first_viewport(permit)?;
                Ok(Opened::source(view))
            },
        )
    }

    /// Show a buried source view again, already moved to the link's target,
    /// once [`resume_buried_source`] has highlighted the rows on screen.
    pub(super) fn resume(view: super::buffer_store::Provider<Box<SourceView>>) -> Self {
        Self {
            target: display_home_path(&view.mark_key().0),
            inner: resume_buried_source(view),
        }
    }

    pub(super) fn opening_status(&self) -> String {
        format!("Opening {}…", self.target)
    }

    pub(super) fn cancelled_status(&self) -> String {
        format!("Cancelled opening {}", self.target)
    }

    pub(super) fn poll(&self) -> Option<Result<Opened, String>> {
        self.inner.poll().map(|result| {
            result.map_err(|error| format!("Could not open {}: {error}", self.target))
        })
    }
}

/// Prepare a source view at its final viewport before the UI may display it.
/// History and mark previews use the same boundary as file opens.
pub(super) fn prepared_source(
    link: FileLink,
    mode: &'static MajorMode,
    mark: SourceMark,
    width: usize,
    height: usize,
    picker_rows: Option<usize>,
    resource: Option<(
        Arc<crate::resource::ResourceData>,
        Option<std::time::SystemTime>,
    )>,
) -> WorkerJob<Opened> {
    WorkerJob::spawn("Source preview", move |permit| {
        permit.check()?;
        let resource = resource.filter(|(data, modified)| {
            data.revision == link.revision
                && (link.revision.is_some()
                    || modified.is_some()
                        && std::fs::metadata(&link.path)
                            .and_then(|metadata| metadata.modified())
                            .ok()
                            == *modified)
        });
        let mut view = match resource {
            Some((resource, _)) => {
                SourceView::from_resource(&link, mode, width, height, None, resource)
            }
            None => SourceView::open_in_mode(&link, mode, width, height),
        }
        .map_err(|error| error.to_string())?;
        view.set_external_picker_rows(picker_rows);
        view.restore_external_mark(mark);
        view.wait_for_first_viewport(permit)?;
        Ok(Opened::source(view))
    })
}

/// Restart a buried source view's highlight worker and wait, off the UI
/// thread, until the rows it will show are highlighted, so its first frame
/// is never plain text: the previous screen stays until then. A worker that
/// could not start or misses the deadline still hands the view back, to show
/// as plain text rather than lose its state; only cancelling drops it.
pub(super) fn resume_buried_source(
    view: super::buffer_store::Provider<Box<SourceView>>,
) -> WorkerJob<Opened> {
    let mut view = view
        .begin_work()
        .unwrap_or_else(|_| panic!("buried runtime is UI-owned"));
    view.prepare_worker_view();
    WorkerJob::spawn("Source preview", move |permit| {
        if view.resume_highlighting() {
            if let Err(error) = view.wait_for_first_viewport(permit) {
                if permit.cancelled() {
                    return Err(error);
                }
            }
        }
        Ok(Opened::Source(view))
    })
}

pub(super) fn prepare_initial_source(
    link: FileLink,
    width: usize,
    height: usize,
) -> WorkerJob<SourceView> {
    WorkerJob::spawn("Source open", move |permit| {
        let mut view = SourceView::open(&link, width, height).map_err(|error| error.to_string())?;
        view.wait_for_first_viewport(permit)?;
        Ok(view)
    })
}

pub(super) fn prepare_existing_source(
    view: SourceView,
    mark: SourceMark,
    width: usize,
    height: usize,
    picker_rows: Option<usize>,
) -> WorkerJob<SourceView> {
    WorkerJob::spawn("Source preview", move |permit| {
        resized_source(view, mark, width, height, picker_rows, permit)
    })
}

/// [`prepare_existing_source`] for a pending visit, which hands back an
/// [`Opened`] like every other job of the navigation.
pub(super) fn prepare_resized_visit(
    mut view: super::buffer_store::Provider<Box<SourceView>>,
    mark: SourceMark,
    width: usize,
    height: usize,
) -> WorkerJob<Opened> {
    view.prepare_worker_view();
    WorkerJob::spawn("Source preview", move |permit| {
        let (identity, payload) = view.split();
        resized_source(*payload, mark, width, height, None, permit).map(|view| {
            Opened::Source(super::buffer_store::Provider::join(
                identity,
                Box::new(view),
            ))
        })
    })
}

/// Keep all prepared reload windows in the same resize/readiness result.
pub(super) fn prepare_resized_reload(
    mut reload: super::navigation::reload::Reloaded,
    width: usize,
    height: usize,
) -> WorkerJob<Opened> {
    WorkerJob::spawn("Reload source resize", move |permit| {
        let Opened::Source(view) = reload.primary else {
            return Err("Reload resize requires a source view".to_owned());
        };
        let mark = view.mark();
        let (identity, payload) = view.split();
        let view = resized_source(*payload, mark, width, height, None, permit)?;
        reload.primary = Opened::Source(super::buffer_store::Provider::join(
            identity,
            Box::new(view),
        ));
        Ok(Opened::Reload(Box::new(reload)))
    })
}

fn resized_source(
    mut view: SourceView,
    mark: SourceMark,
    width: usize,
    height: usize,
    picker_rows: Option<usize>,
    permit: &WorkerPermit,
) -> Result<SourceView, String> {
    view.resize(width, height);
    view.set_external_picker_rows(picker_rows);
    view.restore_external_mark(mark);
    view.wait_for_first_viewport(permit)?;
    Ok(view)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn failed_open_returns_an_error_without_blocking_the_caller() {
        let link = FileLink {
            path: PathBuf::from("/nonexistent/ov-async-open-test.rs"),
            revision: None,
            line: None,
            search: None,
        };
        let job = OpenJob::start(link, 80, 24);
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if let Some(result) = job.poll() {
                assert!(matches!(result, Err(error) if error.contains("ov-async-open-test.rs")));
                break;
            }
            assert!(Instant::now() < deadline, "open worker stopped responding");
            thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn opened_source_has_its_first_syntax_viewport_ready() {
        let path = std::env::temp_dir().join(format!("ov-syntax-open-{}.rs", std::process::id()));
        std::fs::write(&path, "fn highlighted() { let value = 1; }\n").unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: Some(1),
            search: None,
        };
        let job = OpenJob::start(link, 80, 24);
        let deadline = Instant::now() + Duration::from_secs(5);
        let view = loop {
            if let Some(result) = job.poll() {
                break result.unwrap().into_source();
            }
            assert!(
                Instant::now() < deadline,
                "initial syntax viewport was not ready"
            );
            thread::sleep(Duration::from_millis(1));
        };
        assert!(view.first_viewport_ready());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn prepared_mjs_mark_is_styled_at_its_restored_viewport() {
        let path = std::env::temp_dir().join(format!("ov-mark-preview-{}.mjs", std::process::id()));
        let mut content = String::new();
        for index in 0..300 {
            content.push_str(&format!(
                "export const item{index} = /sample/.test('sample');\n"
            ));
        }
        std::fs::write(&path, content).unwrap();
        let job = prepared_source(
            FileLink {
                path: path.clone(),
                revision: None,
                line: None,
                search: None,
            },
            crate::mode::mode_for(&path),
            SourceMark {
                line: 250,
                column: 1,
                screen_offset: 4,
            },
            80,
            24,
            Some(6),
            None,
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        let view = loop {
            if let Some(result) = job.poll() {
                break result.unwrap().into_source();
            }
            assert!(Instant::now() < deadline, "mjs mark preview did not finish");
            thread::sleep(Duration::from_millis(1));
        };
        assert_eq!(view.mark().line, 250);
        assert!(view.first_viewport_ready());
        assert!(view.first_viewport_has_syntax_color());
        std::fs::remove_file(path).unwrap();
    }

    fn expired_control() -> Arc<JobControl> {
        Arc::new(JobControl {
            cancelled: AtomicBool::new(false),
            generation: 0,
            deadline: Instant::now() - DEADLINE_GRACE,
        })
    }

    #[test]
    fn stuck_open_has_a_ui_visible_deadline() {
        let (_send, result) = mpsc::channel();
        let job: WorkerJob<Opened> = WorkerJob {
            result,
            control: expired_control(),
            label: "Source preview",
        };
        assert!(matches!(job.poll(), Some(Err(error)) if error.contains("timed out")));
        assert!(job.control.cancelled.load(Ordering::Relaxed));
    }

    #[test]
    fn open_deadline_names_the_target() {
        let (_send, result) = mpsc::channel();
        let job = OpenJob {
            inner: WorkerJob {
                result,
                control: expired_control(),
                label: "Source preview",
            },
            target: "src/example.rs".to_owned(),
        };
        assert_eq!(job.opening_status(), "Opening src/example.rs…");
        assert!(
            matches!(job.poll(), Some(Err(error)) if error.contains("src/example.rs") && error.contains("timed out"))
        );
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
        let first = WorkerJob::spawn("File preview", |_| {
            Ok(thread::current().name().map(str::to_owned))
        });
        let second = WorkerJob::spawn("Project scan", |_| {
            Ok(thread::current().name().map(str::to_owned))
        });
        assert_eq!(
            wait_for(&first).unwrap().as_deref(),
            Some("ov-file-preview")
        );
        assert_eq!(
            wait_for(&second).unwrap().as_deref(),
            Some("ov-project-scan")
        );
        assert_eq!(thread_name("Source open (x)"), "ov-source-open-x-");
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
            |_| true,
        )
        .err()
        .unwrap();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    }
    /// Every background thread is named `ov-…`: production code starts
    /// threads only through a named builder, `spawn_named` or `WorkerJob`.
    /// Checks the source of every crate in the workspace: no bare
    /// `thread::spawn`, no `spawn` imported bare, no scoped threads, and a
    /// `.name(` between every `Builder::new()` and its `.spawn(`.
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
        // Modules compiled only for tests.
        let test_only = [
            "alloc_count.rs",
            "alloc_regression.rs",
            "window_model_spike.rs",
        ];
        let mut names = Vec::new();
        for file in files {
            if test_only.iter().any(|name| file.ends_with(name)) {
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
            for (start, _) in production.match_indices("Builder::new()") {
                let rest = &production[start..];
                let spawn = rest.find(".spawn(").expect("builder without spawn");
                assert!(
                    rest[..spawn].contains(".name("),
                    "{file} builds an unnamed thread at byte {start}"
                );
            }
            for marker in [".name(\"", "spawn_named(\""] {
                for (start, _) in production.match_indices(marker) {
                    let rest = &production[start + marker.len()..];
                    names.push(rest[..rest.find('"').unwrap()].to_owned());
                }
            }
        }
        assert!(names.len() > 5, "{names:?}");
        for name in &names {
            assert!(name.starts_with("ov-"), "thread name {name:?}");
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

    #[test]
    fn latest_worker_takes_the_newest_waiting_request() {
        let runs = Arc::new(AtomicU64::new(0));
        let counted = Arc::clone(&runs);
        let mut worker = LatestWorker::spawn("Latest test", move |permit, value: u32| {
            counted.fetch_add(1, Ordering::Relaxed);
            assert_eq!(thread::current().name(), Some("ov-latest-test"));
            permit.check()?;
            thread::sleep(Duration::from_millis(5));
            Ok(value * 2)
        });
        for value in 0..50 {
            worker.request(value);
        }
        assert!(worker.pending());
        let result = loop {
            match next_latest(&mut worker) {
                Latest::Current(result) => break result,
                Latest::Stale(value) => assert!(value < 98, "stale {value}"),
            }
        };
        assert_eq!(result, Ok(98));
        assert!(!worker.pending());
        // The first request may start before the others arrive; every one
        // after it but the newest is skipped.
        assert!(runs.load(Ordering::Relaxed) <= 2);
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
            let output = run_command(&mut command, None, start, None, |_| true).unwrap();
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
    #[test]
    fn queued_unpolled_borrowed_result_disposes_after_actual_send() {
        use crate::tui::buffer_store::{
            Availability, BufferStore, IdentityError, Provisional, ResourceKey,
        };
        struct DropProbe(mpsc::Sender<()>);
        impl Drop for DropProbe {
            fn drop(&mut self) {
                let _ = self.0.send(());
            }
        }
        let (signal, dropped) = mpsc::channel();
        let mut store = BufferStore::default();
        let registered = store
            .register(
                Provisional {
                    key: ResourceKey(PathBuf::from("queued.org"), None),
                    payload: DropProbe(signal),
                },
                &crate::mode::ORG_MODE,
            )
            .unwrap();
        let runtime = registered.lease.runtime();
        let borrowed = registered.begin_work().ok().unwrap();
        let job = WorkerJob::spawn("Queued lease disposal", move |_| Ok(borrowed));
        let deadline = Instant::now() + Duration::from_secs(5);
        while Arc::strong_count(&job.control) != 1 {
            assert!(
                Instant::now() < deadline,
                "worker must finish its real send"
            );
            std::thread::yield_now();
        }
        assert_eq!(store.validate(runtime), Ok(Availability::CheckedOut));
        drop(job);
        dropped.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(store.validate(runtime), Err(IdentityError::InvalidBuffer));
    }
}
