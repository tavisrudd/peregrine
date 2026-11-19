//! Reused threads for finite worker jobs.
//!
//! A job goes to an available pool thread, or to a new thread at once:
//! a job blocked on a child process or a long parse cannot delay another.
//! After a job, a resident advertises its slot before collecting its heap.
//! Submission can fill that slot without waiting for collection; the same
//! resident starts the next task only after its collection returns.
//! The first [`resident`]
//! threads of a lane park for good between jobs; a thread started beyond
//! them runs its one job and exits, as every job did before the pool. A
//! parked thread holds the pages its allocator heap keeps, so parking a
//! burst's worth of threads would multiply resident memory. Reuse keeps a
//! thread's caches and allocator heap warm.
//!
//! Three lanes keep their threads apart. The low lane's threads lower their
//! nice value once when they start and run only jobs that asked for it. A
//! normal thread whose priority a job changed anyway cannot raise it back
//! without privilege, so it leaves the pool after that job. The I/O lane
//! runs work that waits on a pipe or a timer, so such waits never take a
//! thread a job could reuse.
//!
//! While a job runs, the thread carries the job's name (`pere-…`, see
//! [`super::thread_name`]) for `top -H`; panic reports read it through
//! [`current_thread_name`]. `PERE_WORKER_AFFINITY=pool` confines pool threads
//! to the cores [`super::affinity`] plans for them. New pool threads restore
//! their original placement before applying this optional pool policy.
//!
//! [`prewarm`] starts each lane's resident threads parked once the first
//! frame is out, so later jobs find a warm thread instead of starting one.
//! In a browser host each thread is a Web Worker whose start costs tens
//! of milliseconds; native reuse also avoids starting another OS thread.

use std::{
    cell::Cell,
    io,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc, Condvar, Mutex, OnceLock, PoisonError,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
};

/// The nice value of the low lane's threads.
const LOW_NICE: i32 = 10;
/// The name of a parked pool thread.
const IDLE_NAME: &str = "pere-pool";

pub type Task = Box<dyn FnOnce() + Send>;

/// Which threads a job runs on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lane {
    /// Ordinary priority.
    Normal,
    /// Lowered CPU priority, for work no frame waits for.
    Low,
    /// Work that waits on I/O or a timer rather than the CPU: the pipe
    /// readers and writer beside every child process and bounded observers
    /// such as the visible-file monitor. Such waits can last the whole
    /// session, so they park apart from the job lanes and never take a
    /// thread a job could reuse.
    Io,
}

/// One pool thread's mailbox: the submitter puts a task in it after taking
/// the thread off the idle list.
struct Slot {
    task: Mutex<Option<Task>>,
    ready: Condvar,
}

struct LaneState {
    idle: Vec<Arc<Slot>>,
    /// Live threads that park between jobs.
    resident: usize,
}

pub struct LanePool {
    lane: Lane,
    state: Mutex<LaneState>,
    pub resident_cap: usize,
    startup_affinity: OnceLock<Arc<super::affinity::StartupAffinity>>,
    /// Threads this lane has started, for tests that check reuse.
    started: OnceLock<AtomicUsize>,
    /// Pool-owned collection control for isolated ordering and memory tests.
    pub collect: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl LanePool {
    pub fn observe_starts_for_test(&self) -> &AtomicUsize {
        self.started.get_or_init(|| AtomicUsize::new(0))
    }
    pub const fn new(lane: Lane, resident_cap: usize) -> Self {
        Self {
            lane,
            state: Mutex::new(LaneState {
                idle: Vec::new(),
                resident: 0,
            }),
            resident_cap,
            startup_affinity: OnceLock::new(),
            started: OnceLock::new(),
            collect: None,
        }
    }
}

/// What a pool thread running a job is called.
#[derive(Clone, Copy)]
pub(super) enum JobTag {
    /// A job label, named by [`super::thread_name`].
    Label(&'static str),
    /// A thread name already in `pere-…` form.
    Thread(&'static str),
}

impl JobTag {
    fn name(self) -> String {
        match self {
            Self::Label(label) => super::thread_name(label),
            Self::Thread(name) => name.to_owned(),
        }
    }
}

thread_local! {
    /// The tag of the job a pool thread is running.
    static JOB_TAG: Cell<Option<JobTag>> = const { Cell::new(None) };
}

/// The calling thread's name for reports: the running pooled job's name,
/// else the thread's own.
pub fn current_thread_name() -> Option<String> {
    JOB_TAG
        .try_with(Cell::get)
        .ok()
        .flatten()
        .map(JobTag::name)
        .or_else(|| thread::current().name().map(str::to_owned))
}

/// How many threads of each lane stay parked between jobs: enough for the
/// usual overlap of a frame's jobs, leaving a core for the UI thread.
pub(super) fn resident(lane: Lane, parallelism: usize) -> usize {
    match lane {
        Lane::Normal => (parallelism / 2).saturating_sub(1).clamp(2, 4),
        Lane::Low => 1,
        // One child process's standard output and standard error, and the
        // visible-file monitor. A run that also feeds standard input while
        // the monitor is live starts one overflow thread, which never waits.
        Lane::Io => 3,
    }
}

pub fn lane(lane: Lane) -> &'static LanePool {
    static NORMAL: OnceLock<LanePool> = OnceLock::new();
    static LOW: OnceLock<LanePool> = OnceLock::new();
    static IO: OnceLock<LanePool> = OnceLock::new();
    let cell = match lane {
        Lane::Normal => &NORMAL,
        Lane::Low => &LOW,
        Lane::Io => &IO,
    };
    // One cgroup and affinity lookup serves every lane.
    static PARALLELISM: OnceLock<usize> = OnceLock::new();
    cell.get_or_init(|| {
        let parallelism =
            *PARALLELISM.get_or_init(|| thread::available_parallelism().map_or(2, usize::from));
        LanePool::new(lane, resident(lane, parallelism))
    })
}

/// Retain original placement in each pool before the UI narrows its mask.
pub fn preserve_startup_affinity(mask: super::CpuMask, report: fn(String)) {
    let startup = Arc::new(super::affinity::StartupAffinity::new(mask, report));
    for kind in [Lane::Normal, Lane::Low, Lane::Io] {
        let _ = lane(kind).startup_affinity.set(Arc::clone(&startup));
    }
}

/// The original mask retained by the pool owner before UI narrowing.
pub(super) fn startup_affinity() -> Option<Arc<super::affinity::StartupAffinity>> {
    lane(Lane::Normal).startup_affinity.get().cloned()
}

/// Starts the resident threads of every lane that are not running yet,
/// parked idle, once per process. The UI thread hands the work to one pool
/// job (an idle thread when one is parked), so it starts at most one thread
/// itself; the job starts the rest.
pub fn prewarm() {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.swap(true, Ordering::Relaxed) {
        return;
    }
    let context = crate::wake::NotificationContext::current_startup_audit_context();
    let job_context = context.clone();
    let _ = submit(
        Lane::Normal,
        Box::new(move || {
            let _context = job_context.map(|context| (*context).install());
            let _name = job_name(JobTag::Thread("pere-pool-prewarm"));
            fill(lane(Lane::Normal));
            fill(lane(Lane::Low));
            fill(lane(Lane::Io));
        }),
        context,
    );
}

/// Starts parked threads until `pool` has its resident count. Threads that
/// are running jobs count, so a repeat call starts nothing.
pub fn fill(pool: &'static LanePool) {
    loop {
        {
            let mut state = pool.state.lock().unwrap_or_else(PoisonError::into_inner);
            if state.resident >= pool.resident_cap {
                return;
            }
            state.resident += 1;
        }
        let context = crate::wake::NotificationContext::current_startup_audit_context();
        if start_thread(pool, true, None, context).is_err() {
            return;
        }
    }
}

thread_local! {
    /// Pool submissions on this thread, for tests of submission sharing.
    pub static TEST_SUBMISSIONS: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

/// Runs `task` on an idle thread of `lane`, or on a new one. Fails only when
/// a new thread cannot be started; the task is then dropped unrun.
pub(super) fn submit(
    lane_kind: Lane,
    task: Task,
    context: Option<Box<crate::wake::NotificationContext>>,
) -> io::Result<()> {
    if let Some(count) = TEST_SUBMISSIONS.get() {
        TEST_SUBMISSIONS.set(Some(count + 1));
    }
    submit_to_with_context(lane(lane_kind), task, context)
}

pub fn submit_to(pool: &'static LanePool, task: Task) -> io::Result<()> {
    submit_to_with_context(pool, task, None)
}

fn submit_to_with_context(
    pool: &'static LanePool,
    task: Task,
    context: Option<Box<crate::wake::NotificationContext>>,
) -> io::Result<()> {
    let mut state = pool.state.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(slot) = state.idle.pop() {
        drop(state);
        *slot.task.lock().unwrap_or_else(PoisonError::into_inner) = Some(task);
        slot.ready.notify_one();
        return Ok(());
    }
    let resident = state.resident < pool.resident_cap;
    if resident {
        state.resident += 1;
    }
    drop(state);
    start_thread(pool, resident, Some(task), context)
}

/// Starts a pool thread that runs `first`, or parks at once without one. A
/// resident thread was already counted; a failed start uncounts it.
fn start_thread(
    pool: &'static LanePool,
    resident: bool,
    first: Option<Task>,
    context: Option<Box<crate::wake::NotificationContext>>,
) -> io::Result<()> {
    let spawned = thread::Builder::new()
        .name(IDLE_NAME.to_owned())
        .spawn(move || {
            {
                let _context = context.map(|context| (*context).install());
                if let Some(startup) = pool.startup_affinity.get() {
                    startup.restore();
                }
                super::affinity::apply_to_pool_thread();
            }
            run_thread(pool, resident, first)
        });
    match spawned {
        Ok(_) => {
            if let Some(started) = pool.started.get() {
                started.fetch_add(1, Ordering::Relaxed);
            }
            Ok(())
        }
        Err(error) => {
            if resident {
                pool.state
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .resident -= 1;
            }
            Err(error)
        }
    }
}

fn run_thread(pool: &'static LanePool, resident: bool, first: Option<Task>) {
    if pool.lane == Lane::Low {
        set_nice(LOW_NICE);
    }
    let baseline = nice();
    let slot = Arc::new(Slot {
        task: Mutex::new(None),
        ready: Condvar::new(),
    });
    let mut task = match first {
        Some(task) => task,
        None => next_task(pool, &slot),
    };
    loop {
        // The job publishes its own result and panic report; a panic that
        // escapes it (in a wake-up, say) leaves nothing of the job behind,
        // so the thread stays in the pool.
        let _ = catch_unwind(AssertUnwindSafe(task));
        reset_after_job();
        // An overflow thread exits; so does one whose priority a job
        // changed, which it cannot undo.
        if !resident || priority_changed(baseline, nice()) {
            break;
        }
        task = next_task(pool, &slot);
    }
    if resident {
        pool.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .resident -= 1;
    }
}

/// Parks the thread on the idle list until a task arrives.
fn next_task(pool: &LanePool, slot: &Arc<Slot>) -> Task {
    pool.state
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .idle
        .push(Arc::clone(slot));
    // A submitter can claim this slot while collection runs. Only this
    // thread takes its task, below, after its own heap collection returns.
    // Do not hold either mutex across collection: admission must not wait.
    if let Some(collect) = &pool.collect {
        collect();
    } else {
        return_free_pages();
    }
    let mut task = slot.task.lock().unwrap_or_else(PoisonError::into_inner);
    loop {
        if let Some(next) = task.take() {
            return next;
        }
        task = slot
            .ready
            .wait(task)
            .unwrap_or_else(PoisonError::into_inner);
    }
}

/// Marks the calling pool thread as running the job `tag` names until the
/// returned guard drops, so `top -H` and panic reports name the job.
pub(super) fn job_name(tag: JobTag) -> JobName {
    JOB_TAG.with(|current| current.set(Some(tag)));
    match tag {
        JobTag::Label(label) => set_os_thread_label(label),
        JobTag::Thread(name) => set_os_thread_name(name),
    }
    JobName
}

pub(super) struct JobName;

impl Drop for JobName {
    fn drop(&mut self) {
        JOB_TAG.with(|current| current.set(None));
        set_os_thread_name(IDLE_NAME);
    }
}

/// Collect native mimalloc free pages before parking. WASIX uses the runtime
/// allocator, whose free blocks remain available in its shared linear heap.
#[cfg(all(target_os = "wasi", target_vendor = "wasmer"))]
fn return_free_pages() {}

#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
fn return_free_pages() {
    // Force release rather than leave purges pending on a thread that may
    // stay parked without allocating again. Collection runs after admission
    // becomes available, but still before this thread starts another task.
    collect_free_pages(true);
}

#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
pub fn collect_free_pages(force: bool) {
    unsafe extern "C" {
        // mimalloc's own entry point, linked through the `mimalloc` crate;
        fn mi_collect(force: bool);
    }
    // SAFETY: mi_collect takes a scalar and collects the current thread's
    // heap through mimalloc's synchronized allocator internals.
    unsafe { mi_collect(force) };
}

/// Clears what a finished job may leave in the thread's locals.
fn reset_after_job() {
    drop(crate::panic_report::take_thread_notice());
}

fn set_os_thread_name(name: &str) {
    // The kernel keeps 15 bytes and a terminating NUL.
    let mut buffer = [0u8; 16];
    let length = name.len().min(15);
    buffer[..length].copy_from_slice(&name.as_bytes()[..length]);
    set_os_thread_name_bytes(&buffer);
}

fn set_os_thread_label(label: &str) {
    // Keep the same 15-byte OS prefix without first building an owned name.
    let mut buffer = [0u8; 16];
    let length = super::thread_name_prefix(label, &mut buffer[..15]);
    buffer[length] = 0;
    set_os_thread_name_bytes(&buffer);
}

fn set_os_thread_name_bytes(buffer: &[u8; 16]) {
    #[cfg(target_os = "linux")]
    if let Ok(name) = std::ffi::CStr::from_bytes_until_nul(buffer) {
        let _ = rustix::thread::set_name(name);
    }
    #[cfg(target_os = "macos")]
    // SAFETY: as above; macOS names only the calling thread.
    unsafe {
        libc::pthread_setname_np(buffer.as_ptr().cast());
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let _ = buffer;
}

fn priority_changed(baseline: Option<i32>, current: Option<i32>) -> bool {
    baseline.is_none() || baseline != current
}

/// The calling thread's nice value (0 where threads have none of their own).
fn nice() -> Option<i32> {
    #[cfg(target_os = "linux")]
    {
        rustix::process::getpriority_process(None).ok()
    }
    #[cfg(not(target_os = "linux"))]
    {
        Some(0)
    }
}

/// Gives the calling thread the low lane's CPU priority: for threads the
/// worker pool does not own that do low-priority work, such as the
/// extension compile pool's.
#[cfg(feature = "ext")]
pub fn lower_priority() {
    set_nice(LOW_NICE);
}

/// The calling thread's nice value, if it is the low lane's.
#[cfg(feature = "ext")]
pub fn has_low_priority() -> bool {
    nice() == Some(LOW_NICE)
}

/// Lowers the calling thread's CPU priority. On Linux the nice value belongs
/// to the thread.
pub(super) fn set_nice(value: i32) {
    #[cfg(target_os = "linux")]
    let _ = rustix::process::setpriority_process(None, value);
    #[cfg(not(target_os = "linux"))]
    let _ = value;
}

/// Accessors for the isolated hop harness use the shared production pool.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub mod hop_access;

/// Waits until at least `count` threads of `pool` are parked.
pub fn wait_idle(pool: &LanePool, count: usize) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while pool.state.lock().unwrap().idle.len() < count {
        assert!(
            std::time::Instant::now() < deadline,
            "the pool threads never parked"
        );
        thread::yield_now();
    }
}

#[cfg(test)]
mod tests;
