//! The structured log on disk: every `ERROR` and `PERF` entry of `*log*`
//! as one JSON record per line, for tracing regressions across sessions and
//! builds. Off unless `config.toml` in the configuration directory says
//! `[log] enabled = true` (see [`super::config`]).
//!
//! [`MessageLog`](super::message_log::MessageLog) is the one producer: its
//! entry type carries every kind, so each producer logs once, to `*log*`,
//! and the entry is forwarded here. The UI thread only builds the line and
//! enqueues it on a bounded channel, dropping and counting when it is full;
//! a named writer thread (`pere-disk-log`) owns the file. The file is
//! `peregrine.jsonl` in `$XDG_STATE_HOME/peregrine` (else
//! `~/.local/state/peregrine`), created on first write and moved to
//! `peregrine.jsonl.1` (replacing the older one) when it would pass
//! [`SIZE_CAP`] and the rotation lock is free. A write failure is
//! reported once in `*log*`; the writer then stops and later records are
//! dropped.

use super::message_log::{EntryKind, Level, LogEntry};
use crate::command_name::NameDisplay;
use pere_core::mode::MajorMode;
use serde_json::{Map, Value, json};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::thread::JoinHandle;
use std::time::Duration;

/// The file grows to about this size before it is rotated.
pub(super) const SIZE_CAP: u64 = 4 * 1024 * 1024;
/// Records waiting for the writer; a full queue drops and counts.
const QUEUE_LIMIT: usize = 256;
const FILE_NAME: &str = "peregrine.jsonl";

/// The build that wrote a record, as the `pere` binary passed it in.
fn build(identity: crate::BuildIdentity) -> Value {
    let identity = identity.resolved();
    json!({
        "rev": identity.rev,
        "dirty": identity.dirty,
        "profile": identity.profile,
        "version": env!("CARGO_PKG_VERSION"),
    })
}

/// Where the viewer is when an entry is logged: kept current by the event
/// loop, only while the log is on.
#[derive(Default)]
struct Context {
    file: Option<PathBuf>,
    mode: Option<&'static MajorMode>,
    size: (usize, usize),
}

/// Unacknowledged records and any failure not already shown in the session.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct ShutdownReport {
    pub(super) unknown: u64,
    pub(super) failure: Option<String>,
}

impl ShutdownReport {
    pub(super) fn message(self) -> Option<String> {
        match (self.unknown, self.failure) {
            (0, None) => None,
            (count, None) => Some(format!(
                "peregrine: {count} disk log records have unknown outcome at shutdown"
            )),
            (0, Some(error)) => Some(format!("peregrine: disk log stopped: {error}")),
            (count, Some(error)) => Some(format!(
                "peregrine: disk log stopped: {error}; {count} disk log records have unknown outcome at shutdown"
            )),
        }
    }
}

/// The disk log: the queue to the writer thread and the context records
/// carry.
pub(super) struct DiskLog {
    sender: Option<SyncSender<String>>,
    dropped: Arc<AtomicU64>,
    failure: crate::worker::UiReceiver<String>,
    writer: Option<JoinHandle<()>>,
    finished: crate::worker::UiReceiver<()>,
    pending: Arc<AtomicU64>,
    context: Context,
    /// The running executable, which every record names.
    build: crate::BuildIdentity,
}

impl DiskLog {
    /// Starts the writer for `dir`; every record names `build`. Nothing is
    /// created until the first record arrives.
    pub(super) fn start(dir: PathBuf, build: crate::BuildIdentity) -> Self {
        Self::start_with(dir, SIZE_CAP, QUEUE_LIMIT, build)
    }

    fn start_with(dir: PathBuf, cap: u64, queue: usize, build: crate::BuildIdentity) -> Self {
        let (sender, receiver) = sync_channel(queue);
        let dropped = Arc::new(AtomicU64::new(0));
        let (finished_tx, finished) = crate::worker::ui_channel(crate::wake::LOG_RESULTS);
        let pending = Arc::new(AtomicU64::new(0));
        let (failed, failure) = crate::worker::ui_channel(crate::wake::LOG_RESULTS);
        let writer = {
            let dropped = dropped.clone();
            let pending = pending.clone();
            std::thread::Builder::new()
                .name("pere-disk-log".to_owned())
                .spawn(move || {
                    // Records are built on the UI thread and name the build;
                    // read an installed revision here first, so they rarely
                    // wait for it (`BuildIdentity::resolved`).
                    let _ = build.resolved();
                    if let Err(error) = write_all(&dir, cap, &receiver, &dropped, &pending, build) {
                        let _ = failed.publish(format!(
                            "{}: {error}",
                            crate::paths::display_home_path(&dir)
                        ));
                    }
                    let _ = finished_tx.publish(());
                })
                .ok()
        };
        Self {
            sender: Some(sender),
            dropped,
            failure,
            writer,
            finished,
            pending,
            context: Context::default(),
            build,
        }
    }

    /// Records where the viewer is; the clone happens only on a change.
    pub(super) fn set_context(
        &mut self,
        file: &Path,
        mode: &'static MajorMode,
        size: (usize, usize),
    ) {
        if self.context.file.as_deref() != Some(file) {
            self.context.file = Some(file.to_owned());
        }
        self.context.mode = Some(mode);
        self.context.size = size;
    }

    /// Forwards an entry when it is an error or a performance report.
    pub(super) fn log(&self, entry: &LogEntry) {
        let Some(record) = record(entry, &self.context, self.build) else {
            return;
        };
        let Some(sender) = &self.sender else {
            return;
        };
        let line = record.to_string();
        self.pending.fetch_add(1, Ordering::Relaxed);
        match sender.try_send(line) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                self.pending.fetch_sub(1, Ordering::Relaxed);
                self.dropped.fetch_add(1, Ordering::Relaxed);
            }
            // The writer stopped after a failure it already reported.
            Err(TrySendError::Disconnected(_)) => {
                self.pending.fetch_sub(1, Ordering::Relaxed);
            }
        }
    }

    /// At process quit, report outstanding records and any unconsumed failure.
    pub(super) fn shutdown(mut self, deadline: Duration) -> ShutdownReport {
        self.sender.take();
        let _ = self.finished.recv_timeout(deadline);
        // Quit must not wait for thread teardown after its acknowledgement.
        self.writer.take();
        ShutdownReport {
            unknown: self.pending.load(Ordering::Acquire),
            failure: self.take_failure(),
        }
    }

    /// The write failure, once, for `*log*`.
    pub(super) fn take_failure(&self) -> Option<String> {
        self.failure.try_recv().ok()
    }
}

impl Drop for DiskLog {
    /// Lets the writer finish what is queued, so a quitting viewer keeps its
    /// last records.
    fn drop(&mut self) {
        self.sender.take();
        if let Some(writer) = self.writer.take() {
            let _ = writer.join();
        }
    }
}

/// The record of an entry, or `None` for an entry that is neither an error
/// nor a performance report.
fn record(entry: &LogEntry, context: &Context, identity: crate::BuildIdentity) -> Option<Value> {
    if !matches!(entry.level, Level::Error | Level::Perf) {
        return None;
    }
    let mut file = context.file.clone();
    let mut terminal = json!({ "width": context.size.0, "height": context.size.1 });
    let mut mode = context
        .mode
        .map(|mode| mode.name.render(NameDisplay::Qualified));
    let mut figures = Map::new();
    let (kind, message) = match &entry.kind {
        EntryKind::FrameOutlier(report) => {
            let phases = report.phases;
            let us = |time: std::time::Duration| time.as_micros() as u64;
            figures.extend([
                ("trigger".to_owned(), json!(report.trigger.label())),
                ("budget_us".to_owned(), json!(us(report.budget))),
                ("total_us".to_owned(), json!(us(report.total))),
                (
                    "phases_us".to_owned(),
                    json!({
                        "input": us(phases.input),
                        "update": us(phases.update),
                        "code_hold": us(phases.code_hold),
                        "canvas": us(phases.canvas),
                        "present": us(phases.present),
                        "paced": us(phases.paced),
                    }),
                ),
                ("view".to_owned(), json!(report.context.view)),
                (
                    "rows_written".to_owned(),
                    json!(report.context.rows_written),
                ),
                (
                    "bytes_written".to_owned(),
                    json!(report.context.bytes_written),
                ),
                ("held".to_owned(), json!(report.context.held)),
            ]);
            if let Some(wait) = &report.wait {
                let details: Vec<Vec<String>> = super::interaction_wait::rows(wait, report.work)
                    .iter()
                    .map(|row| row.iter().map(crate::org_node::OrgText::plain).collect())
                    .collect();
                figures.insert("input_wait".to_owned(), json!(wait));
                figures.insert("processing_bits".to_owned(), json!(report.work));
                figures.insert("input_details".to_owned(), json!(details));
            }
            file = Some(report.context.file.path.clone());
            let kind = if report.trigger == super::frame_timing::Trigger::Startup {
                "startup_over_budget"
            } else {
                "frame_over_budget"
            };
            (kind, report.summary())
        }
        EntryKind::RenderFallback {
            path, line, what, ..
        } => {
            figures.insert("construct".to_owned(), json!(what));
            figures.insert("line".to_owned(), json!(line));
            file = Some(path.clone());
            (
                "render_fallback",
                format!("Reference render of {}: {what}", path.display()),
            )
        }
        EntryKind::Link { target, event } => ("link_failed", event.summary(target)),
        EntryKind::InteractionRejected(report) => {
            file = Some(report.file.clone());
            mode = Some(report.mode.clone());
            terminal = serde_json::to_value(&report.terminal).expect("terminal context serializes");
            figures.insert(
                "interaction".to_owned(),
                serde_json::to_value(report).expect("diagnostic report serializes"),
            );
            ("interaction_rejected", report.message.clone())
        }
        EntryKind::Notice { text } => ("error", text.clone()),
        EntryKind::FileOpened { .. }
        | EntryKind::FileOpening { .. }
        | EntryKind::DuplicateId { .. } => return None,
    };
    Some(json!({
        "time": super::local_time::rfc3339_millis(&super::local_time::of(entry.at)),
        "pid": std::process::id(),
        "kind": kind,
        "level": entry.level.keyword(),
        "build": build(identity),
        "file": file,
        "mode": mode,
        "terminal": terminal,
        "figures": figures,
        "message": message,
    }))
}

/// The writer thread's loop: one line per record, flushed at once.
fn write_all(
    dir: &Path,
    cap: u64,
    receiver: &Receiver<String>,
    dropped: &AtomicU64,
    pending: &AtomicU64,
    identity: crate::BuildIdentity,
) -> std::io::Result<()> {
    let path = dir.join(FILE_NAME);
    let mut file = None;
    let mut lock = None;
    let mut append_lock = None;
    while let Ok(line) = receiver.recv() {
        if lock.is_none() {
            std::fs::create_dir_all(dir)?;
            lock = Some(open_regular(&dir.join("peregrine.jsonl.lock"))?);
            append_lock = Some(open_regular(&dir.join("peregrine.jsonl.append.lock"))?);
        }
        let lock = lock.as_ref().expect("lock opened");
        let append_lock = append_lock.as_ref().expect("append lock opened");
        let missed = dropped.swap(0, Ordering::Relaxed);
        let notice = (missed > 0).then(|| {
            json!({
                "time": super::local_time::rfc3339_millis(&super::local_time::now()),
                "pid": std::process::id(), "kind": "dropped", "build": build(identity),
                "figures": { "count": missed },
                "message": format!("{missed} records dropped: the writer queue was full"),
            })
            .to_string()
        });
        for line in notice.iter().chain(std::iter::once(&line)) {
            let bytes = format!("{line}\n");
            let length = bytes.len() as u64;
            let hard_cap = cap.saturating_mul(2);
            if length > hard_cap {
                return Err(std::io::Error::other(
                    "disk log record exceeds the hard size limit",
                ));
            }
            loop {
                if let Some(_rotation) = LogLock::try_acquire(lock, true)? {
                    refresh_file(&mut file, &path)?;
                    let size = file.as_ref().expect("opened").metadata()?.len();
                    if size > 0 && size.saturating_add(length) > cap {
                        std::fs::rename(&path, dir.join(format!("{FILE_NAME}.1")))?;
                        file = Some(open_regular(&path)?);
                    }
                }
                // The append lock serializes size admission among shared-lock
                // holders, so simultaneous appenders cannot exceed the hard cap.
                if let Some(_append) = LogLock::try_acquire(append_lock, true)?
                    && let Some(_shared) = LogLock::try_acquire(lock, false)?
                {
                    refresh_file(&mut file, &path)?;
                    let current = file.as_mut().expect("opened");
                    if current.metadata()?.len().saturating_add(length) <= hard_cap {
                        current.write_all(bytes.as_bytes())?;
                        break;
                    }
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        pending.fetch_sub(1, Ordering::Release);
    }
    Ok(())
}

fn refresh_file(file: &mut Option<std::fs::File>, path: &Path) -> std::io::Result<()> {
    if file
        .as_ref()
        .map(|f| same_file(f, path))
        .transpose()?
        .unwrap_or(false)
    {
        return Ok(());
    }
    *file = Some(open_regular(path)?);
    Ok(())
}

fn open_regular(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::other("disk log path is not a regular file"));
    }
    Ok(file)
}

#[cfg(unix)]
fn same_file(file: &std::fs::File, path: &Path) -> std::io::Result<bool> {
    use std::os::unix::fs::MetadataExt;
    let held = file.metadata()?;
    match std::fs::metadata(path) {
        Ok(current) => Ok(held.dev() == current.dev() && held.ino() == current.ino()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}
#[cfg(not(unix))]
fn same_file(_file: &std::fs::File, _path: &Path) -> std::io::Result<bool> {
    Ok(false)
}

struct LogLock<'a>(&'a std::fs::File);
impl<'a> LogLock<'a> {
    fn try_acquire(file: &'a std::fs::File, exclusive: bool) -> std::io::Result<Option<Self>> {
        #[cfg(unix)]
        {
            let result = if exclusive {
                file.try_lock()
            } else {
                file.try_lock_shared()
            };
            match result {
                Ok(()) => (),
                Err(std::fs::TryLockError::WouldBlock) => return Ok(None),
                Err(std::fs::TryLockError::Error(error)) => return Err(error),
            }
        }
        #[cfg(not(unix))]
        let _ = exclusive;
        Ok(Some(Self(file)))
    }
}
impl Drop for LogLock<'_> {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            let _ = self.0.unlock();
        }
    }
}

#[cfg(test)]
pub(super) mod tests;
