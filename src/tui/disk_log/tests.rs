use super::super::frame_timing::{FrameContext, FrameReport, Phases, Trigger};
use super::super::message_log::{LinkEvent, MessageLog};
use super::*;
use crate::test_fixtures::FixtureDir;
use std::sync::mpsc::channel;
use std::time::Duration;

/// A real writer with one deliberately unacknowledged record, so the
/// shutdown report proves the runner invoked the bounded shutdown boundary.
pub(in crate::tui) fn log_with_pending_record(dir: PathBuf) -> DiskLog {
    let disk = DiskLog::start(dir, crate::BuildIdentity::DEV);
    disk.pending.fetch_add(1, Ordering::Relaxed);
    disk
}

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
        at: crate::tui::local_time::now(),
        level: Level::Error,
        kind: EntryKind::InteractionRejected(Box::new(report)),
    };
    let recorded = record(&entry, &Context::default(), crate::BuildIdentity::DEV).unwrap();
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

/// A release identity, distinct from the dev fallback, so a record shows
/// the identity the log was given.
const RELEASE: crate::BuildIdentity = crate::BuildIdentity {
    rev: "0123456789ab",
    dirty: true,
    profile: "release",
};

fn logging(dir: &Path) -> MessageLog {
    let mut log = MessageLog::default();
    log.enable_disk_log(DiskLog::start(dir.to_owned(), RELEASE));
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
        // Records name the identity the log was started with.
        assert_eq!(record["build"]["rev"], RELEASE.rev);
        assert_eq!(record["build"]["profile"], "release");
        assert_eq!(record["build"]["version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(record["build"]["dirty"], true);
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
    assert!(
        records[1]["message"]
            .as_str()
            .unwrap()
            .contains("no opener")
    );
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
    let disk = DiskLog::start_with(
        dir.path().to_owned(),
        600,
        QUEUE_LIMIT,
        crate::BuildIdentity::DEV,
    );
    let mut log = MessageLog::default();
    log.enable_disk_log(disk);
    for index in 0..12 {
        log.push_error(format!("Preview failed: {index}"));
    }
    drop(log);
    let current = std::fs::metadata(dir.path().join(FILE_NAME)).unwrap().len();
    let older = std::fs::metadata(dir.path().join("peregrine.jsonl.1"))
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
    let mut disk = DiskLog::start_with(
        PathBuf::from("/nonexistent"),
        SIZE_CAP,
        1,
        crate::BuildIdentity::DEV,
    );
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
    write_all(
        dir.path(),
        SIZE_CAP,
        &receiver,
        &dropped,
        &AtomicU64::new(1),
        crate::BuildIdentity::DEV,
    )
    .unwrap();
    let records = records(dir.path());
    assert_eq!(records[0]["kind"], "dropped");
    assert_eq!(records[0]["figures"]["count"], 3);
    assert_eq!(records[1]["kind"], "error");
}

#[test]
fn a_write_failure_is_reported_once_in_the_log() {
    let dir = FixtureDir::new(&[("file", b"not a directory")]);
    let mut log = MessageLog::default();
    log.enable_disk_log(DiskLog::start(
        dir.path().join("file").join("state"),
        crate::BuildIdentity::DEV,
    ));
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
    let seen = log.disk.take().unwrap().shutdown(Duration::from_secs(2));
    assert_eq!(seen.unknown, 1);
    assert!(seen.failure.is_none());

    let disk = DiskLog::start(
        dir.path().join("file").join("state"),
        crate::BuildIdentity::DEV,
    );
    let entry = LogEntry {
        at: crate::tui::local_time::now(),
        level: Level::Error,
        kind: EntryKind::Notice {
            text: "unreported failure".to_owned(),
        },
    };
    disk.log(&entry);
    crate::test_fixtures::poll_until(
        || disk.writer.as_ref().unwrap().is_finished().then_some(()),
        "failed disk writer",
    );
    let report = disk.shutdown(Duration::from_secs(2));
    assert_eq!(report.unknown, 1);
    let message = report.message().unwrap();
    assert!(message.contains("disk log stopped"));
    assert!(message.contains("1 disk log records have unknown outcome"));
}

#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
#[test]
fn idle_writer_failure_publishes_before_its_notification() {
    let wake = crate::wake::UiWake::new().unwrap();
    let dir = FixtureDir::new(&[("file", b"not a directory")]);
    let mut log = MessageLog::default();
    log.enable_disk_log(DiskLog::start(
        dir.path().join("file").join("state"),
        crate::BuildIdentity::DEV,
    ));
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

#[cfg(unix)]
fn wait_for_text(path: &Path, text: &str) {
    crate::test_fixtures::poll_until(
        || {
            std::fs::read_to_string(path)
                .ok()?
                .contains(text)
                .then_some(())
        },
        &format!("disk log record {text}"),
    );
}

#[cfg(unix)]
#[test]
fn exclusive_peer_delays_append_until_release() {
    let dir = FixtureDir::new(&[]);
    std::fs::create_dir_all(dir.path()).unwrap();
    let lock = open_regular(&dir.path().join("peregrine.jsonl.lock")).unwrap();
    let guard = LogLock::try_acquire(&lock, true).unwrap().unwrap();
    let disk = DiskLog::start_with(
        dir.path().to_owned(),
        SIZE_CAP,
        QUEUE_LIMIT,
        crate::BuildIdentity::DEV,
    );
    let entry = LogEntry {
        at: crate::tui::local_time::now(),
        level: Level::Error,
        kind: EntryKind::Notice {
            text: "queued while locked".to_owned(),
        },
    };
    disk.log(&entry);
    assert!(
        disk.finished
            .recv_timeout(Duration::from_millis(20))
            .is_err()
    );
    assert!(!dir.path().join(FILE_NAME).exists());
    drop(guard);
    assert_eq!(
        disk.shutdown(Duration::from_secs(2)),
        ShutdownReport::default()
    );
    assert_eq!(records(dir.path())[0]["message"], "queued while locked");
}

#[cfg(unix)]
#[test]
fn shared_peer_skips_rotation_until_next_write() {
    let dir = FixtureDir::new(&[]);
    std::fs::create_dir_all(dir.path()).unwrap();
    std::fs::write(dir.path().join(FILE_NAME), "123456789\n").unwrap();
    let lock = open_regular(&dir.path().join("peregrine.jsonl.lock")).unwrap();
    let guard = LogLock::try_acquire(&lock, false).unwrap().unwrap();
    let (sender, receiver) = sync_channel(4);
    let root = dir.path().to_owned();
    let writer = std::thread::spawn(move || {
        write_all(
            &root,
            15,
            &receiver,
            &AtomicU64::new(0),
            &AtomicU64::new(3),
            crate::BuildIdentity::DEV,
        )
        .unwrap()
    });
    sender.send("abcdefghi".to_owned()).unwrap();
    sender.send("jklmnopqr".to_owned()).unwrap();
    sender.send("stuvwxyz!".to_owned()).unwrap();
    wait_for_text(&dir.path().join(FILE_NAME), "jklmnopqr");
    assert_eq!(
        std::fs::metadata(dir.path().join(FILE_NAME)).unwrap().len(),
        30
    );
    assert!(
        !std::fs::read_to_string(dir.path().join(FILE_NAME))
            .unwrap()
            .contains("stuvwxyz!")
    );
    assert!(!dir.path().join("peregrine.jsonl.1").exists());
    drop(guard);
    drop(sender);
    writer.join().unwrap();
    let older = std::fs::read_to_string(dir.path().join("peregrine.jsonl.1")).unwrap();
    let current = std::fs::read_to_string(dir.path().join(FILE_NAME)).unwrap();
    assert!(older.contains("abcdefghi") && older.contains("jklmnopqr"));
    assert!(current.contains("stuvwxyz!"));
    for name in [FILE_NAME, "peregrine.jsonl.1"] {
        assert!(std::fs::metadata(dir.path().join(name)).unwrap().len() <= 30);
    }
}

#[cfg(unix)]
#[test]
fn hard_bound_uses_the_existing_queue_drop_accounting() {
    let dir = FixtureDir::new(&[]);
    std::fs::create_dir_all(dir.path()).unwrap();
    std::fs::write(dir.path().join(FILE_NAME), vec![b'x'; 3990]).unwrap();
    let lock = open_regular(&dir.path().join("peregrine.jsonl.lock")).unwrap();
    let guard = LogLock::try_acquire(&lock, false).unwrap().unwrap();
    let disk = DiskLog::start_with(dir.path().to_owned(), 2000, 1, crate::BuildIdentity::DEV);
    let entry = LogEntry {
        at: crate::tui::local_time::now(),
        level: Level::Error,
        kind: EntryKind::Notice {
            text: "queued".to_owned(),
        },
    };
    for _ in 0..4 {
        disk.log(&entry);
    }
    let size_before_release = std::fs::metadata(dir.path().join(FILE_NAME)).map(|m| m.len());
    drop(guard);
    assert_eq!(size_before_release.unwrap(), 3990);
    assert_eq!(
        disk.shutdown(Duration::from_secs(2)),
        ShutdownReport::default()
    );
    let dropped: u64 = [FILE_NAME, "peregrine.jsonl.1"]
        .iter()
        .flat_map(|name| {
            std::fs::read_to_string(dir.path().join(name))
                .unwrap_or_default()
                .lines()
                .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                .filter(|record| record["kind"] == "dropped")
                .filter_map(|record| record["figures"]["count"].as_u64())
                .collect::<Vec<_>>()
        })
        .sum();
    assert!(dropped >= 2, "reported {dropped} dropped records");
    for name in [FILE_NAME, "peregrine.jsonl.1"] {
        assert!(std::fs::metadata(dir.path().join(name)).unwrap().len() <= 4000);
    }
}

#[test]
fn record_larger_than_hard_cap_fails_without_blocking() {
    let dir = FixtureDir::new(&[]);
    let (sender, receiver) = sync_channel(1);
    sender.send("record too long".to_owned()).unwrap();
    drop(sender);
    let error = write_all(
        dir.path(),
        4,
        &receiver,
        &AtomicU64::new(0),
        &AtomicU64::new(1),
        crate::BuildIdentity::DEV,
    )
    .unwrap_err();
    assert!(error.to_string().contains("hard size limit"));
}

#[cfg(unix)]
#[test]
fn fifo_is_rejected_and_failure_is_reported_once() {
    let dir = FixtureDir::new(&[]);
    std::fs::create_dir_all(dir.path()).unwrap();
    crate::test_fixtures::test_fifo(&dir.path().join(FILE_NAME), 0o600);
    let mut log = logging(dir.path());
    log.push_error("fifo".to_owned());
    let until = std::time::Instant::now() + Duration::from_secs(2);
    while !log.poll_disk_log() {
        assert!(std::time::Instant::now() < until);
        std::thread::yield_now();
    }
    assert!(!log.poll_disk_log());
    let start = std::time::Instant::now();
    drop(log);
    assert!(start.elapsed() < Duration::from_secs(1));
}

#[test]
fn quit_deadline_counts_in_flight_and_queued_records() {
    for acknowledge_before_exit in [false, true] {
        let (sender, receiver) = sync_channel(2);
        let (finished_tx, finished) = crate::worker::ui_channel(crate::wake::LOG_RESULTS);
        let (release, held) = channel();
        let (started_tx, started) = channel();
        let pending = Arc::new(AtomicU64::new(2));
        let writer_pending = pending.clone();
        let writer = std::thread::spawn(move || {
            let _in_flight = receiver.recv().unwrap();
            if acknowledge_before_exit {
                writer_pending.store(0, Ordering::Release);
                let _ = finished_tx.publish(());
            }
            started_tx.send(()).unwrap();
            held.recv().unwrap();
        });
        sender.send("in flight".to_owned()).unwrap();
        sender.send("queued".to_owned()).unwrap();
        started.recv_timeout(Duration::from_secs(2)).unwrap();
        let (_, failure) = crate::worker::ui_channel(crate::wake::LOG_RESULTS);
        let disk = DiskLog {
            sender: Some(sender),
            dropped: Arc::new(AtomicU64::new(0)),
            failure,
            writer: Some(writer),
            finished,
            pending,
            context: Context::default(),
            build: crate::BuildIdentity::DEV,
        };
        let (result_tx, result_rx) = channel();
        let shutdown = std::thread::spawn(move || {
            result_tx
                .send(disk.shutdown(Duration::from_millis(20)))
                .unwrap();
        });
        let result = result_rx.recv_timeout(Duration::from_millis(100));
        release.send(()).unwrap();
        shutdown.join().unwrap();
        let expected = if acknowledge_before_exit { 0 } else { 2 };
        assert_eq!(
            result.unwrap(),
            ShutdownReport {
                unknown: expected,
                failure: None
            }
        );
    }
}

#[cfg(unix)]
#[test]
fn stale_writer_reopens_after_two_peer_rotations() {
    let dir = FixtureDir::new(&[]);
    let spawn = || {
        let (tx, rx) = sync_channel(16);
        let root = dir.path().to_owned();
        let thread = std::thread::spawn(move || {
            write_all(
                &root,
                30,
                &rx,
                &AtomicU64::new(0),
                &AtomicU64::new(16),
                crate::BuildIdentity::DEV,
            )
            .unwrap()
        });
        (tx, thread)
    };
    let (a, ta) = spawn();
    let (b, tb) = spawn();
    a.send("aaaaaaaaa".to_owned()).unwrap();
    wait_for_text(&dir.path().join(FILE_NAME), "aaaaaaaaa");
    for value in [
        "bbbbbbbbb",
        "ccccccccc",
        "ddddddddd",
        "eeeeeeeee",
        "fffffffff",
        "ggggggggg",
    ] {
        b.send(value.to_owned()).unwrap();
        wait_for_text(&dir.path().join(FILE_NAME), value);
    }
    a.send("zzzzzzzzz".to_owned()).unwrap();
    wait_for_text(&dir.path().join(FILE_NAME), "zzzzzzzzz");
    drop(a);
    drop(b);
    ta.join().unwrap();
    tb.join().unwrap();
    let retained = [FILE_NAME, "peregrine.jsonl.1"]
        .iter()
        .map(|name| std::fs::read_to_string(dir.path().join(name)).unwrap_or_default())
        .collect::<String>();
    for line in [
        "ddddddddd",
        "eeeeeeeee",
        "fffffffff",
        "ggggggggg",
        "zzzzzzzzz",
    ] {
        assert!(retained.contains(line), "missing {line}: {retained}");
    }
    for name in [FILE_NAME, "peregrine.jsonl.1"] {
        assert!(std::fs::metadata(dir.path().join(name)).unwrap().len() <= 30);
    }
}

#[cfg(unix)]
#[test]
fn rotation_contenders_keep_records_in_named_files() {
    let dir = FixtureDir::new(&[]);
    std::fs::create_dir_all(dir.path()).unwrap();
    std::fs::write(dir.path().join(FILE_NAME), "123456789\n").unwrap();
    let barrier = Arc::new(std::sync::Barrier::new(3));
    let spawn = |line: &'static str| {
        let root = dir.path().to_owned();
        let barrier = barrier.clone();
        std::thread::spawn(move || {
            let (tx, rx) = sync_channel(1);
            tx.send(line.to_owned()).unwrap();
            drop(tx);
            barrier.wait();
            write_all(
                &root,
                20,
                &rx,
                &AtomicU64::new(0),
                &AtomicU64::new(1),
                crate::BuildIdentity::DEV,
            )
            .unwrap();
        })
    };
    let a = spawn("aaaaaaaaa");
    let b = spawn("bbbbbbbbb");
    barrier.wait();
    a.join().unwrap();
    b.join().unwrap();
    let content = [FILE_NAME, "peregrine.jsonl.1"]
        .iter()
        .map(|name| std::fs::read_to_string(dir.path().join(name)).unwrap_or_default())
        .collect::<String>();
    assert!(
        content.contains("aaaaaaaaa") && content.contains("bbbbbbbbb"),
        "{content}"
    );
}

#[cfg(unix)]
#[test]
fn log_locks_share_and_exclude_until_unlocked() {
    let dir = FixtureDir::new(&[]);
    std::fs::create_dir_all(dir.path()).unwrap();
    let path = dir.path().join("lock");
    let a = open_regular(&path).unwrap();
    let b = open_regular(&path).unwrap();
    let shared_a = LogLock::try_acquire(&a, false).unwrap().unwrap();
    let shared_b = LogLock::try_acquire(&b, false).unwrap().unwrap();
    drop(shared_b);
    assert!(LogLock::try_acquire(&b, true).unwrap().is_none());
    drop(shared_a);
    let exclusive = LogLock::try_acquire(&b, true).unwrap().unwrap();
    assert!(LogLock::try_acquire(&a, false).unwrap().is_none());
    drop(exclusive);
    assert!(LogLock::try_acquire(&a, true).unwrap().is_some());
}
