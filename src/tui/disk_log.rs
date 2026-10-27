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
mod tests {
    use super::super::frame_timing::{FrameContext, FrameReport, Phases, Trigger};
    use super::super::message_log::{LinkEvent, MessageLog};
    use super::*;
    use crate::test_fixtures::FixtureDir;
    use std::time::Duration;

    #[test]
    fn rejected_interaction_uses_captured_context_even_when_disk_context_is_stale() {
        use super::super::interaction_diagnostics::{Reason, Report};
        let report = Report {
            command: "core/store-link".to_owned(),
            reason: Reason::StoreLink("Point has no file position yet"),
            message: "Point has no file position yet".to_owned(),
            file: PathBuf::from("cards:org-view/list.org"),
            mode: "core/fundamental-mode".to_owned(),
            terminal: super::super::interaction_diagnostics::Terminal {
                width: 54,
                height: 30,
            },
            context: json!({"point": null, "pending": {"refreshed": true}, "snapshot_current": false}),
        };
        let expected = serde_json::to_value(&report).unwrap();
        let entry = LogEntry {
            at: chrono::Local::now(),
            level: Level::Error,
            kind: EntryKind::InteractionRejected(Box::new(report)),
        };
        let recorded = record(&entry, &Context::default()).unwrap();
        assert_eq!(recorded["kind"], "interaction_rejected");
        assert_eq!(recorded["file"], "cards:org-view/list.org");
        assert_eq!(recorded["mode"], "core/fundamental-mode");
        assert_eq!(recorded["terminal"], json!({"width": 54, "height": 30}));
        assert_eq!(recorded["figures"]["interaction"], expected);
    }

    fn records(dir: &Path) -> Vec<Value> {
        let text = std::fs::read_to_string(dir.join(FILE_NAME)).unwrap_or_default();
        text.lines()
            .map(|line| serde_json::from_str(line).expect("each line is one JSON record"))
            .collect()
    }

    fn report(trigger: Trigger) -> FrameReport {
        FrameReport {
            wait: None,
            work: None,
            trigger,
            budget: Duration::from_millis(8),
            total: Duration::from_millis(21),
            phases: Phases {
                canvas: Duration::from_millis(15),
                ..Phases::default()
            },
            context: FrameContext {
                view: "core/org-mode".to_owned(),
                file: super::super::frame_timing::report_path("/n/a.org".into(), Some(4)),
                window: "100x30".to_owned(),
                rows_written: 30,
                bytes_written: 4096,
                held: None,
            },
        }
    }

    fn logging(dir: &Path) -> MessageLog {
        let mut log = MessageLog::default();
        log.enable_disk_log(DiskLog::start(dir.to_owned()));
        let mode = crate::mode::mode_for(Path::new("a.org"));
        log.set_disk_context(Path::new("/n/a.org"), mode, (100, 30));
        log
    }

    #[test]
    fn nothing_is_written_with_the_setting_off() {
        let dir = FixtureDir::new(&[]);
        let mut log = MessageLog::default();
        log.push_error("Preview failed: x".to_owned());
        log.push_frame(report(Trigger::Wake));
        drop(log);
        assert!(!dir.path().exists());
    }

    #[test]
    fn each_error_and_perf_kind_is_one_record_naming_the_build() {
        let dir = FixtureDir::new(&[]);
        let mut log = logging(&dir.path().join("state"));
        log.push_error("Preview failed for a.org: no such file".to_owned());
        log.push_link("https://x.test/", LinkEvent::Failed("no opener".to_owned()));
        log.push_frame(report(Trigger::Wake));
        log.push_frame(report(Trigger::Startup));
        let org = crate::mode::mode_for(Path::new("b.org"));
        log.push_render_fallback(Path::new("/n/b.org"), org, Some(7), "timestamp");
        // Neither an INFO nor a WARN entry is recorded.
        log.push("Opened b.org".to_owned());
        log.push_warning("Faces: x".to_owned());
        log.push_link("https://x.test/", LinkEvent::Opened);
        drop(log);
        let records = records(&dir.path().join("state"));
        let kinds: Vec<_> = records
            .iter()
            .map(|r| r["kind"].as_str().unwrap())
            .collect();
        assert_eq!(
            kinds,
            [
                "error",
                "link_failed",
                "frame_over_budget",
                "startup_over_budget",
                "render_fallback"
            ]
        );
        for record in &records {
            assert_eq!(record["build"]["rev"], env!("OV_BUILD_REV"));
            assert_eq!(record["build"]["profile"], env!("OV_BUILD_PROFILE"));
            assert_eq!(record["build"]["version"], env!("CARGO_PKG_VERSION"));
            assert!(record["build"]["dirty"].is_boolean());
            assert!(record["time"].as_str().unwrap().contains('T'));
            assert_eq!(record["terminal"]["width"], 100);
            assert_eq!(record["mode"], "core/org-mode");
        }
        assert_eq!(records[0]["level"], "ERROR");
        assert_eq!(records[0]["file"], "/n/a.org");
        assert_eq!(
            records[0]["message"],
            "Preview failed for a.org: no such file"
        );
        assert!(records[1]["message"]
            .as_str()
            .unwrap()
            .contains("no opener"));
        assert_eq!(records[2]["level"], "PERF");
        assert_eq!(records[2]["figures"]["total_us"], 21_000);
        assert_eq!(records[2]["figures"]["budget_us"], 8_000);
        assert_eq!(records[2]["figures"]["phases_us"]["canvas"], 15_000);
        assert_eq!(records[2]["figures"]["rows_written"], 30);
        assert_eq!(records[2]["file"], "/n/a.org");
        assert_eq!(records[4]["figures"]["construct"], "timestamp");
        assert_eq!(records[4]["figures"]["line"], 7);
        assert_eq!(records[4]["file"], "/n/b.org");
    }

    #[test]
    fn slow_log_uses_the_same_named_admission_rows_as_details() {
        let dir = FixtureDir::new(&[]);
        let mut log = logging(dir.path());
        let wait = crate::event_trace::InputWait {
            path: crate::event_trace::InputWaitPath::Query,
            ended: crate::event_trace::WaitEnd::KernelWake,
            placement: "unpinned",
            cpu: Some(3),
            read_ns: Some(10),
            publish_ns: Some(20),
            wake_ns: Some(30),
            admission_ns: Some(40),
            ..Default::default()
        };
        let work = crate::event_trace::ProcessingBits {
            pending: crate::wake::MODE_RESULTS,
            armed: u64::from(crate::tui::frame_state::SOURCE_DEMAND_DIRTY),
            collected: crate::wake::SOURCE_RESULTS,
        };
        let mut frame = report(Trigger::Wake);
        frame.wait = Some(wait);
        frame.work = Some(work);
        log.push_frame(frame);
        drop(log);
        let records = records(dir.path());
        let rows: Vec<Vec<String>> = crate::tui::interaction_wait::rows(&wait, Some(work))
            .iter()
            .map(|row| row.iter().map(crate::org_node::OrgText::plain).collect())
            .collect();
        assert_eq!(records[0]["figures"]["input_details"], json!(rows));
        let text = records[0]["figures"]["input_details"].to_string();
        for expected in [
            "kernel wake",
            "cursor query",
            "mode results",
            "source demand",
            "source results",
            "Queue:",
            "3 / unpinned",
        ] {
            assert!(text.contains(expected), "missing {expected}: {text}");
        }
    }

    #[test]
    fn a_multi_line_message_stays_one_line_of_valid_json() {
        let dir = FixtureDir::new(&[]);
        let mut log = logging(dir.path());
        let text = "Thread panicked: \"x\"\n\tat src/a.rs:1\u{1b}[0m \\ done";
        log.push_error(text.to_owned());
        drop(log);
        let raw = std::fs::read_to_string(dir.path().join(FILE_NAME)).unwrap();
        assert_eq!(raw.lines().count(), 1);
        assert_eq!(records(dir.path())[0]["message"], text);
    }

    #[test]
    fn the_file_rotates_at_the_size_cap() {
        let dir = FixtureDir::new(&[]);
        let disk = DiskLog::start_with(dir.path().to_owned(), 600, QUEUE_LIMIT);
        let mut log = MessageLog::default();
        log.enable_disk_log(disk);
        for index in 0..12 {
            log.push_error(format!("Preview failed: {index}"));
        }
        drop(log);
        let current = std::fs::metadata(dir.path().join(FILE_NAME)).unwrap().len();
        let older = std::fs::metadata(dir.path().join("org-view.jsonl.1"))
            .unwrap()
            .len();
        assert!(
            current <= 600 && older <= 600 && older > 0,
            "{current} {older}"
        );
        let last = records(dir.path()).pop().unwrap();
        assert_eq!(last["message"], "Preview failed: 11");
    }

    #[test]
    fn a_full_queue_drops_and_counts_and_the_writer_reports_the_count() {
        let dropped = AtomicU64::new(0);
        let (sender, receiver) = sync_channel(1);
        let mut disk = DiskLog::start_with(PathBuf::from("/nonexistent"), SIZE_CAP, 1);
        // Stand in for the writer with a channel nobody drains.
        disk.sender = Some(sender);
        let mut log = MessageLog::default();
        log.enable_disk_log(disk);
        for index in 0..4 {
            log.push_error(format!("Preview failed: {index}"));
        }
        let disk = log.disk.as_ref().unwrap();
        assert_eq!(disk.dropped.load(Ordering::Relaxed), 3);
        assert_eq!(receiver.try_iter().count(), 1);
        // The writer puts the count before the next record it writes.
        let dir = FixtureDir::new(&[]);
        let (sender, receiver) = sync_channel(4);
        dropped.store(3, Ordering::Relaxed);
        sender.send("{\"kind\":\"error\"}".to_owned()).unwrap();
        drop(sender);
        write_all(dir.path(), SIZE_CAP, &receiver, &dropped).unwrap();
        let records = records(dir.path());
        assert_eq!(records[0]["kind"], "dropped");
        assert_eq!(records[0]["figures"]["count"], 3);
        assert_eq!(records[1]["kind"], "error");
    }

    #[test]
    fn a_write_failure_is_reported_once_in_the_log() {
        let dir = FixtureDir::new(&[("file", b"not a directory")]);
        let mut log = MessageLog::default();
        log.enable_disk_log(DiskLog::start(dir.path().join("file").join("state")));
        log.push_error("Preview failed: a".to_owned());
        // The writer stops after the failure; wait for its report.
        let mut reports = 0;
        for _ in 0..200 {
            reports += usize::from(log.poll_disk_log());
            if reports > 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        log.push_error("Preview failed: b".to_owned());
        reports += usize::from(log.poll_disk_log());
        assert_eq!(reports, 1);
        let text = log.org_source().text;
        assert_eq!(text.matches("Disk log stopped").count(), 1, "{text}");
    }

    #[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
    #[test]
    fn idle_writer_failure_publishes_before_its_notification() {
        let wake = crate::wake::UiWake::new().unwrap();
        let dir = FixtureDir::new(&[("file", b"not a directory")]);
        let mut log = MessageLog::default();
        log.enable_disk_log(DiskLog::start(dir.path().join("file").join("state")));
        log.push_error("Wake marker".into());
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while wake.notifier.worker_bits() & crate::wake::LOG_RESULTS == 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "writer did not notify UI"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(log.poll_disk_log(), "payload must precede the wake");
        assert!(!log.poll_disk_log());
        let text = log.org_source().text;
        assert_eq!(text.matches("Disk log stopped").count(), 1);
    }

    #[test]
    fn forwarding_with_the_setting_off_allocates_nothing() {
        let mut source = MessageLog::default();
        source.push_error("Preview failed: a".to_owned());
        let entry = source.entries().next().unwrap();
        let mut log = MessageLog::default();
        let mode = crate::mode::mode_for(Path::new("a.org"));
        let ((), allocations) = crate::alloc_count::count_allocations(|| {
            log.forward_to_disk(entry);
            log.set_disk_context(Path::new("/n/a.org"), mode, (100, 30));
            let _ = log.poll_disk_log();
        });
        assert_eq!(allocations, 0);
    }
}
