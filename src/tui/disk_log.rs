//! The structured log on disk: every `ERROR` and `PERF` entry of `*log*`
//! as one JSON record per line, for tracing regressions across sessions and
//! builds. Off unless `config.toml` in the configuration directory says
//! `[log] enabled = true` (see [`super::config`]).
//!
//! [`MessageLog`](super::message_log::MessageLog) is the one producer: its
//! entry type carries every kind, so each producer logs once, to `*log*`,
//! and the entry is forwarded here. The UI thread only builds the line and
//! enqueues it on a bounded channel, dropping and counting when it is full;
//! a named writer thread (`ov-disk-log`) owns the file. The file is
//! `org-view.jsonl` in `$XDG_STATE_HOME/org-view` (else
//! `~/.local/state/org-view`), created on first write and moved to
//! `org-view.jsonl.1` (replacing the older one) when it would pass
//! [`SIZE_CAP`], so two files hold the recent past. A write failure is
//! reported once in `*log*`; the writer then stops and later records are
//! dropped.

use super::message_log::{EntryKind, Level, LogEntry};
use crate::command_name::NameDisplay;
use crate::mode::MajorMode;
use serde_json::{json, Map, Value};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TrySendError};
use std::sync::Arc;
use std::thread::JoinHandle;

/// The file grows to about this size before it is rotated.
pub(super) const SIZE_CAP: u64 = 4 * 1024 * 1024;
/// Records waiting for the writer; a full queue drops and counts.
const QUEUE_LIMIT: usize = 256;
const FILE_NAME: &str = "org-view.jsonl";

/// The build that wrote a record, embedded by `build.rs`.
fn build() -> Value {
    json!({
        "rev": env!("OV_BUILD_REV"),
        "dirty": env!("OV_BUILD_DIRTY") == "1",
        "profile": env!("OV_BUILD_PROFILE"),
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

/// The disk log: the queue to the writer thread and the context records
/// carry.
pub(super) struct DiskLog {
    sender: Option<SyncSender<String>>,
    dropped: Arc<AtomicU64>,
    failure: crate::worker::UiReceiver<String>,
    writer: Option<JoinHandle<()>>,
    context: Context,
}

impl DiskLog {
    /// Starts the writer for `dir`. Nothing is created until the first
    /// record arrives.
    pub(super) fn start(dir: PathBuf) -> Self {
        Self::start_with(dir, SIZE_CAP, QUEUE_LIMIT)
    }

    fn start_with(dir: PathBuf, cap: u64, queue: usize) -> Self {
        let (sender, receiver) = sync_channel(queue);
        let dropped = Arc::new(AtomicU64::new(0));
        let (failed, failure) = crate::worker::ui_channel(crate::wake::LOG_RESULTS);
        let writer = {
            let dropped = dropped.clone();
            std::thread::Builder::new()
                .name("ov-disk-log".to_owned())
                .spawn(move || {
                    if let Err(error) = write_all(&dir, cap, &receiver, &dropped) {
                        let _ = failed.publish(format!(
                            "{}: {error}",
                            crate::paths::display_home_path(&dir)
                        ));
                    }
                })
                .ok()
        };
        Self {
            sender: Some(sender),
            dropped,
            failure,
            writer,
            context: Context::default(),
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
        let Some(record) = record(entry, &self.context) else {
            return;
        };
        let Some(sender) = &self.sender else {
            return;
        };
        let line = record.to_string();
        match sender.try_send(line) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                self.dropped.fetch_add(1, Ordering::Relaxed);
            }
            // The writer stopped after a failure it already reported.
            Err(TrySendError::Disconnected(_)) => {}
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
fn record(entry: &LogEntry, context: &Context) -> Option<Value> {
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
        EntryKind::FileOpened { .. } | EntryKind::DuplicateId { .. } => return None,
    };
    Some(json!({
        "time": entry.at.to_rfc3339_opts(chrono::SecondsFormat::Millis, false),
        "pid": std::process::id(),
        "kind": kind,
        "level": entry.level.keyword(),
        "build": build(),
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
) -> std::io::Result<()> {
    let path = dir.join(FILE_NAME);
    let mut file: Option<(std::fs::File, u64)> = None;
    while let Ok(line) = receiver.recv() {
        let missed = dropped.swap(0, Ordering::Relaxed);
        let notice = (missed > 0).then(|| {
            json!({
                "time": chrono::Local::now()
                    .to_rfc3339_opts(chrono::SecondsFormat::Millis, false),
                "pid": std::process::id(),
                "kind": "dropped",
                "build": build(),
                "figures": { "count": missed },
                "message": format!("{missed} records dropped: the writer queue was full"),
            })
            .to_string()
        });
        for line in notice.iter().chain(std::iter::once(&line)) {
            let length = line.len() as u64 + 1;
            if file
                .as_ref()
                .is_some_and(|(_, size)| *size > 0 && size + length > cap)
            {
                file = None;
                std::fs::rename(&path, dir.join(format!("{FILE_NAME}.1")))?;
            }
            if file.is_none() {
                std::fs::create_dir_all(dir)?;
                let opened = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&path)?;
                let size = opened.metadata()?.len();
                file = Some((opened, size));
            }
            if let Some((file, size)) = &mut file {
                // One `write` per record: appended lines of several
                // viewers stay whole.
                file.write_all(format!("{line}\n").as_bytes())?;
                *size += length;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
