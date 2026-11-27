//! Drive the real loop through typed input and completed-frame barriers.

use super::support::{TestFrame, TestOutput, isolated};
use crate::document::OutlineDocument;
use crate::document::mode::{MARKDOWN_MODE, ORG_MODE};
use crate::document::prepared_text::Projection;
use crate::glyph_width::visible_width;
use crate::resource::DiskState;
use crate::tui::bootstrap::Initialized;
use crate::tui::frame_state::{Fixture, session};
use crate::tui::navigation::{Buffer, DocumentBuffer, Leave};
use crate::tui::presenter::UiOutput;
use crate::tui::resize_events::WinchFlag;
use crate::tui::{
    self,
    key_input::{self, PollResult, Source},
};
use crate::tui::{App, run_core_loop};
use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    fs::{self, write},
    io,
    rc::Rc,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

// Linux exposes the state and wait channel of every pool thread at the watchdog.
fn thread_states() -> Vec<String> {
    let Ok(entries) = std::fs::read_dir("/proc/self/task") else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|entry| {
            let path = entry.path();
            format!(
                "{:?}: {} {} {}",
                entry.file_name(),
                std::fs::read_to_string(path.join("comm"))
                    .unwrap_or_default()
                    .trim(),
                std::fs::read_to_string(path.join("status"))
                    .unwrap_or_default()
                    .lines()
                    .find(|line| line.starts_with("State:"))
                    .unwrap_or(""),
                std::fs::read_to_string(path.join("wchan"))
                    .unwrap_or_default()
                    .trim()
            )
        })
        .collect()
}

#[derive(Debug)]
pub(in crate::tui) enum Step {
    Frame(&'static str),
    /// A frame that shows every text, for content that a worker fills in
    /// after the frame showing the input.
    FrameWithAll(&'static [&'static str]),
    FrameWithout(&'static str),
    /// Reach this frame using worker doorbells, without a blocking timeout turn.
    DoorbellFrame(&'static str),
    /// The latest frame shows the text, whether or not an earlier step
    /// already checked it; otherwise wait for a new frame that does. For a
    /// command that redraws only when it changes what is shown.
    Shown(&'static str),
    EchoClock(Rc<Cell<Option<Instant>>>, Option<Instant>),
    Input(Duration, Event),
    Click(Duration, &'static str, Option<u16>),
    /// Click the second text in the first row that shows the first, for a
    /// target whose text other rows can also show.
    ClickIn(Duration, &'static str, &'static str),
    RepeatClick(Duration),
    Timeout,
    // Ignore nonblocking probes; consume only the eventual idle wait.
    IdleTimeout,
    Worker,
    MarkLabels(std::sync::mpsc::Sender<()>),
    /// The stalled label job's result deadline, set once the job is spawned.
    MarkDeadline(Rc<Cell<Option<Instant>>>),
    Release(std::sync::mpsc::Sender<()>),
    // Publish a detached-program notice, which the loop adds to `*log*`.
    Notice(&'static str),
    AwaitExit,
    Error(u8),
    Signal,
}

pub(in crate::tui) struct Script {
    steps: VecDeque<Step>,
    output: Rc<RefCell<TestOutput>>,
    epoch: Instant,
    deadline: Instant,
    last_frame: usize,
    checkpoints: Rc<RefCell<Vec<usize>>>,
    worker: Option<crate::worker::WorkerJob<()>>,
    last_click: Option<(u16, u16)>,
    worker_trace: Arc<Mutex<Vec<(&'static str, Instant)>>>,
    waits: Vec<(Instant, Duration, bool, bool, PollResult, Duration)>,
    /// The last input read was the `M--` quit.
    quit_read: bool,
}

impl Script {
    pub(in crate::tui) fn new(
        output: Rc<RefCell<TestOutput>>,
        checkpoints: Rc<RefCell<Vec<usize>>>,
        steps: impl IntoIterator<Item = Step>,
    ) -> Self {
        let steps: VecDeque<_> = steps.into_iter().collect();
        let mut last = Duration::ZERO;
        for step in &steps {
            if let Step::Input(offset, _)
            | Step::Click(offset, _, _)
            | Step::ClickIn(offset, _, _)
            | Step::RepeatClick(offset) = step
            {
                assert!(*offset >= last, "script timestamps must be ordered");
                last = *offset;
            }
        }
        Self {
            steps,
            output,
            epoch: Instant::now() - Duration::from_secs(1),
            deadline: Instant::now() + Duration::from_secs(10),
            last_frame: 0,
            checkpoints,
            worker: None,
            last_click: None,
            worker_trace: Arc::new(Mutex::new(Vec::new())),
            waits: Vec::new(),
            quit_read: false,
        }
    }
    /// Wait the whole timeout for a worker wake. A wake byte whose worker
    /// bits the loop already collected (the publisher sets the bits before it
    /// writes the byte, so a preempted publisher writes after the collection)
    /// stays readable until the loop's next collection, and makes every
    /// scripted wait return at once without a wake; this keeps waiting
    /// through it instead of reporting that early return as quiet.
    fn wait_for_wake(timeout: Duration) -> io::Result<bool> {
        let started = Instant::now();
        loop {
            let left = timeout.saturating_sub(started.elapsed());
            if key_input::wait_scripted_wake(left)? {
                return Ok(true);
            }
            if left.is_zero() || started.elapsed() >= timeout {
                return Ok(false);
            }
            std::thread::yield_now();
        }
    }
    /// Expire the watchdog after `limit` instead of the default.
    #[cfg(test)]
    fn with_watchdog(mut self, limit: Duration) -> Self {
        self.deadline = Instant::now() + limit;
        self
    }
    fn wait(&self, timeout: Duration) -> io::Result<PollResult> {
        if key_input::wait_scripted_wake(timeout.min(Duration::from_millis(20)))? {
            Ok(PollResult::Worker)
        } else {
            Ok(PollResult::Timeout)
        }
    }
}

thread_local! {
    static TRACE_CAPTURE: RefCell<Option<(crate::event_trace::Reader, Vec<crate::event_trace::Record>)>> =
        const { RefCell::new(None) };
}

/// The test's trace reader, drained on every input poll the way the
/// production collector drains at each frame boundary. Draining only after
/// the run let a slow host fill the bounded transport with one publication
/// per idle pass and drop the last commands' records.
pub(in crate::tui) struct TraceCapture;

impl TraceCapture {
    pub(in crate::tui) fn start() -> Self {
        let reader = crate::event_trace::start_session(256, 256, Instant::now()).unwrap();
        TRACE_CAPTURE.set(Some((reader, Vec::new())));
        Self
    }

    fn drain() {
        TRACE_CAPTURE.with_borrow_mut(|capture| {
            if let Some((reader, records)) = capture.as_mut() {
                while let Ok(batch) = reader.try_recv() {
                    records.extend(batch.records[..batch.len].iter().flatten().copied());
                }
            }
        });
    }

    /// Every record captured since the previous call, with none dropped.
    pub(in crate::tui) fn records(&self) -> Vec<crate::event_trace::Record> {
        crate::event_trace::flush();
        Self::drain();
        TRACE_CAPTURE.with_borrow_mut(|capture| {
            let (reader, records) = capture.as_mut().expect("trace capture installed");
            assert_eq!(
                reader.counter_handle().dropped_count(),
                0,
                "trace records dropped"
            );
            std::mem::take(records)
        })
    }
}

impl Drop for TraceCapture {
    fn drop(&mut self) {
        TRACE_CAPTURE.set(None);
    }
}

impl Source for Script {
    fn poll(&mut self, timeout: Duration) -> io::Result<PollResult> {
        TraceCapture::drain();
        loop {
            if Instant::now() >= self.deadline {
                return Err(io::Error::other(format!(
                    "script watchdog expired at {:?}; worker events {:?}; waits (start, timeout, ready before, ready after, wake, remaining) {:#?}; pool (idle, started, resident) {:?}; threads {:#?}",
                    self.steps.front(),
                    self.worker_trace.lock().unwrap(),
                    self.waits,
                    crate::worker::hop_pool::report_snapshot(),
                    thread_states()
                )));
            }
            match self.steps.front() {
                Some(Step::Signal) => {
                    self.steps.pop_front();
                    // The isolated child has installed the real signal handler.
                    assert_eq!(unsafe { libc::raise(libc::SIGTERM) }, 0);
                    return Ok(PollResult::Worker);
                }
                Some(Step::Error(kind)) => {
                    return Err(match kind {
                        0 => key_input::InputEnded::TerminalLost.into(),
                        1 => key_input::InputEnded::FatalSignal.into(),
                        _ => io::Error::other("injected input failure"),
                    });
                }
                Some(Step::AwaitExit) => return self.wait(timeout),
                Some(Step::EchoClock(clock, now)) => {
                    clock.set(*now);
                    self.steps.pop_front();
                    return Ok(PollResult::Timeout);
                }
                Some(Step::Release(_)) => {
                    let Some(Step::Release(release)) = self.steps.pop_front() else {
                        unreachable!()
                    };
                    release.send(()).map_err(io::Error::other)?;
                }
                Some(Step::Notice(text)) => {
                    tui::external::push_notice((*text).to_owned());
                    self.steps.pop_front();
                }
                Some(
                    Step::Input(..) | Step::Click(..) | Step::ClickIn(..) | Step::RepeatClick(..),
                ) => return Ok(PollResult::Ready),
                Some(Step::IdleTimeout) if timeout.is_zero() => return Ok(PollResult::Timeout),
                Some(Step::IdleTimeout | Step::Timeout) => {
                    self.steps.pop_front();
                    return Ok(PollResult::Timeout);
                }
                Some(
                    step @ (Step::Frame(_)
                    | Step::DoorbellFrame(_)
                    | Step::FrameWithout(_)
                    | Step::FrameWithAll(_)
                    | Step::Shown(_)),
                ) => {
                    let shows = |frame: &TestFrame, text: &str| {
                        frame.rows.iter().any(|row| row.contains(text))
                    };
                    let wanted = |frame: &TestFrame| match step {
                        Step::Frame(text) | Step::Shown(text) | Step::DoorbellFrame(text) => {
                            shows(frame, text)
                        }
                        Step::FrameWithout(text) => !shows(frame, text),
                        Step::FrameWithAll(texts) => texts.iter().all(|text| shows(frame, text)),
                        _ => unreachable!(),
                    };
                    let output = self.output.borrow();
                    let fresh =
                        output.frames.len() > self.last_frame || matches!(step, Step::Shown(_));
                    if fresh && output.frames.last().is_some_and(wanted) {
                        self.last_frame = output.frames.len();
                        self.checkpoints.borrow_mut().push(self.last_frame - 1);
                        drop(output);
                        self.steps.pop_front();
                    } else {
                        drop(output);
                        if matches!(step, Step::DoorbellFrame(_)) && !timeout.is_zero() {
                            // The watchdog bounds a broken fixture; no timeout turn is
                            // delivered to the loop to collect a missing notification.
                            assert!(
                                Self::wait_for_wake(Duration::from_secs(5))?,
                                "registered effect requires a fallback timeout: {step:?}"
                            );
                            return Ok(PollResult::Worker);
                        }
                        return self.wait(timeout);
                    }
                }
                Some(Step::MarkLabels(_)) if timeout.is_zero() => {
                    return Ok(PollResult::Timeout);
                }
                Some(Step::MarkLabels(_)) => {
                    assert!(
                        timeout > Duration::from_millis(16),
                        "pending labels scheduled a retry: {timeout:?}"
                    );
                    // Other startup workers can publish before this owner is
                    // quiet. Let the loop collect them before holding the gate.
                    if Self::wait_for_wake(Duration::from_millis(40))? {
                        return Ok(PollResult::Worker);
                    }
                    let Some(Step::MarkLabels(release)) = self.steps.pop_front() else {
                        unreachable!()
                    };
                    release.send(()).unwrap();
                    assert!(
                        Self::wait_for_wake(Duration::from_secs(5))?,
                        "completed labels did not wake the loop"
                    );
                    return Ok(PollResult::Worker);
                }
                Some(Step::MarkDeadline(_)) if timeout.is_zero() => {
                    return Ok(PollResult::Timeout);
                }
                Some(Step::MarkDeadline(due)) => {
                    let due = due.get().expect("stalled label job spawned");
                    if Instant::now() >= due {
                        // A slow host reached the deadline before the loop's
                        // first blocking wait; the loop timed the job out in
                        // a nonblocking pass, and the next step checks the
                        // frame that reports it.
                        self.steps.pop_front();
                        return Ok(PollResult::Timeout);
                    }
                    assert!(
                        timeout <= Duration::from_secs(2),
                        "mark deadline not included in wait: {timeout:?}"
                    );
                    if key_input::wait_scripted_wake(timeout)? {
                        return Ok(PollResult::Worker);
                    }
                    self.steps.pop_front();
                    return Ok(PollResult::Timeout);
                }
                Some(Step::Worker) => {
                    if self.worker.is_none() {
                        let started = Arc::clone(&self.worker_trace);
                        let published = Arc::clone(&self.worker_trace);
                        self.worker =
                            Some(crate::worker::WorkerJob::spawn_waking_observed_for_test(
                                "script wake",
                                move || {
                                    published
                                        .lock()
                                        .unwrap()
                                        .push(("published", Instant::now()))
                                },
                                move |_| {
                                    started.lock().unwrap().push(("started", Instant::now()));
                                    Ok(())
                                },
                            ));
                    }
                    let before = self.worker.as_ref().is_some_and(|job| job.result_ready());
                    let wait_start = Instant::now();
                    let ready = self.wait(timeout)?;
                    let after = self.worker.as_ref().is_some_and(|job| job.result_ready());
                    self.waits.push((
                        wait_start,
                        timeout,
                        before,
                        after,
                        ready,
                        self.deadline.saturating_duration_since(Instant::now()),
                    ));
                    if ready == PollResult::Worker
                        && self.worker.as_ref().is_some_and(|job| job.result_ready())
                    {
                        let job = self.worker.take().expect("started script worker");
                        job.poll()
                            .expect("published script worker")
                            .expect("script worker succeeded");
                        self.steps.pop_front();
                    }
                    return Ok(ready);
                }
                // A quit waits for pending saves, such as the `M-x` history
                // write; the save's worker wake ends that wait.
                None if self.quit_read => return self.wait(timeout),
                None => return Err(io::Error::other("script exhausted before quit")),
            }
        }
    }
    fn read(&mut self) -> io::Result<Event> {
        self.read_stamped().map(|(event, _, _)| event)
    }
    fn read_stamped(&mut self) -> io::Result<(Event, Instant, Instant)> {
        let (offset, event, click) = match self.steps.pop_front() {
            Some(Step::Input(offset, event)) => (offset, Some(event), None),
            Some(step @ (Step::Click(offset, text, _) | Step::ClickIn(offset, _, text))) => {
                let (row_text, column) = match step {
                    Step::Click(_, _, column) => (text, column),
                    Step::ClickIn(_, row_text, _) => (row_text, None),
                    _ => unreachable!(),
                };
                let output = self.output.borrow();
                let frame = output
                    .frames
                    .last()
                    .ok_or_else(|| io::Error::other("click needs a completed frame"))?;
                let (row, byte) = frame
                    .rows
                    .iter()
                    .enumerate()
                    .find(|(_, line)| line.contains(row_text))
                    .and_then(|(row, line)| line.find(text).map(|byte| (row, byte)))
                    .ok_or_else(|| io::Error::other(format!("click target {text:?} is absent")))?;
                let column =
                    column.unwrap_or_else(|| visible_width(&frame.rows[row][..byte]) as u16);
                (offset, None, Some((column, row as u16)))
            }
            Some(Step::RepeatClick(offset)) => {
                self.last_frame = self.output.borrow().frames.len();
                (
                    offset,
                    None,
                    Some(
                        self.last_click
                            .ok_or_else(|| io::Error::other("repeat needs a click"))?,
                    ),
                )
            }
            _ => return Err(io::Error::other("script read without input")),
        };
        let event = if let Some(event) = event {
            event
        } else {
            let (column, row) = click.expect("click coordinates");
            self.last_click = Some((column, row));
            self.steps.push_front(Step::Input(
                offset,
                Event::Mouse(MouseEvent {
                    kind: MouseEventKind::Up(MouseButton::Left),
                    column,
                    row,
                    modifiers: KeyModifiers::NONE,
                }),
            ));
            Event::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column,
                row,
                modifiers: KeyModifiers::NONE,
            })
        };
        if let Event::Resize(width, height) = event {
            self.output.borrow_mut().size = (width, height);
        }
        self.quit_read = matches!(&event, Event::Key(key)
            if key.code == KeyCode::Char('-') && key.modifiers == KeyModifiers::ALT);
        let at = self.epoch + offset;
        Ok((event, at, at))
    }
}

pub(in crate::tui) use crate::test_fixtures::key;

fn assert_cursor(frame: &TestFrame, cursor: (usize, usize), row: &str, cell: char) {
    assert_eq!(frame.cursor, Some(cursor));
    let text = pere_text::strip_ansi(&frame.rows[cursor.1]);
    assert_eq!(text.trim_end(), row);
    assert_eq!(text.chars().nth(cursor.0), Some(cell));
}

/// Record the normalisation order oracle on this thread from now on.
fn record_effects() {
    tui::input_orchestration::EFFECTS.set(Some(Vec::new()));
}

/// The recorded normalisation effects, one list per normalised input; the
/// rule that ends an input's normalisation is the last in its list.
fn normalised_turns() -> Vec<Vec<&'static str>> {
    const ENDS: &[&str] = &[
        "wake",
        "ignored",
        "override-quit",
        "entry-event",
        "launcher-bury",
        "launcher-hold",
        "cursor-cancel",
        "hold",
        "route",
    ];
    let effects = tui::input_orchestration::EFFECTS.take().expect("recording");
    let mut turns = vec![Vec::new()];
    for effect in effects {
        turns.last_mut().unwrap().push(effect);
        if ENDS.contains(&effect) {
            turns.push(Vec::new());
        }
    }
    assert_eq!(turns.pop(), Some(Vec::new()), "unended normalisation");
    turns
}

fn document_script_fixture() -> (
    crate::test_fixtures::FixtureDir,
    std::path::PathBuf,
    crate::document::OutlineDocument,
) {
    let fixture = crate::test_fixtures::FixtureDir::new(&[(
        "sample.org",
        b"* First\nBody\n* Second\nMore\n",
    )]);
    let path = fixture.path().join("sample.org");
    let source = crate::document::OutlineDocument::from_source(
        &crate::document::mode::ORG_MODE,
        "* First\nBody\n* Second\nMore\n",
        &path,
    );
    (fixture, path, source)
}

pub(in crate::tui) fn initialize_document_script(
    source: &crate::document::OutlineDocument,
    path: &std::path::Path,
    transport: &mut tui::presenter::UiOutput,
) -> Box<tui::bootstrap::Initialized<'static>> {
    tui::bootstrap::initialize(
        source,
        path,
        None,
        false,
        tui::bootstrap::Startup::for_test(),
        transport,
    )
    .unwrap()
}

#[test]
fn document_loop_replays_events_and_worker_wake() {
    if !super::support::isolated(
        module_path!(),
        "document_loop_replays_events_and_worker_wake",
    )
    .0
    {
        return;
    }
    let (_fixture, path, source) = document_script_fixture();
    let output = Rc::new(RefCell::new(TestOutput::new()));
    let checkpoints = Rc::new(RefCell::new(Vec::new()));
    let script = Script::new(
        Rc::clone(&output),
        Rc::clone(&checkpoints),
        [
            Step::Frame("First"),
            Step::Input(
                Duration::from_millis(1),
                key(KeyCode::Down, KeyModifiers::NONE),
            ),
            Step::Frame("Second"),
            Step::Click(Duration::from_millis(2), "Second", None),
            Step::Frame("Second"),
            Step::Input(
                Duration::from_millis(3),
                key(KeyCode::Char('x'), KeyModifiers::NONE),
            ),
            Step::Worker,
            Step::Input(
                Duration::from_millis(3),
                key(KeyCode::Char('b'), KeyModifiers::NONE),
            ),
            Step::Frame("Buffers"),
            Step::Input(
                Duration::from_millis(4),
                key(KeyCode::Char('g'), KeyModifiers::CONTROL),
            ),
            Step::Frame("First"),
            Step::Timeout,
            Step::Worker,
            Step::Input(Duration::from_millis(5), Event::Resize(54, 30)),
            Step::Frame("First"),
            Step::Input(
                Duration::from_millis(6),
                key(KeyCode::Char('-'), KeyModifiers::ALT),
            ),
        ],
    );
    let _session = key_input::ScriptSession::start(script).unwrap();
    let mut transport = tui::presenter::UiOutput::memory(Rc::clone(&output));
    let mut initialized = initialize_document_script(&source, &path, &mut transport);
    let (result, _) =
        tui::run_initialized_core(&source, None, &mut transport, &mut initialized, false);
    std::assert_matches!(result.unwrap(), crate::pick::Outcome::Cancelled);
    assert_eq!(transport.size().unwrap(), (54, 30));
    let captured = output.borrow();
    assert!(captured.frames.len() >= 5);
    let saved_checkpoints = checkpoints.borrow();
    assert_cursor(
        &captured.frames[saved_checkpoints[0]],
        (0, 0),
        "● First",
        '●',
    );
    assert_cursor(
        &captured.frames[saved_checkpoints[1]],
        (2, 1),
        "  Body",
        'B',
    );
    assert_cursor(
        &captured.frames[saved_checkpoints[2]],
        (2, 2),
        "● Second",
        'S',
    );
    assert!(captured.frames.iter().any(|frame| frame.size == (54, 30)));
    assert!(
        captured
            .frames
            .iter()
            .any(|frame| frame.rows.iter().any(|row| row.contains("Buffers")))
    );
    assert_eq!(captured.size, (54, 30));
    assert!(captured.frames.iter().any(|frame| {
        frame
            .rows
            .iter()
            .any(|row| pere_text::strip_ansi(row).contains("First"))
    }));
    drop(saved_checkpoints);
    drop(captured);
    drop(_session);

    // Reuse the settled loop and its output. The final quit is also counted.
    for pass in 0..3 {
        initialized.root_path = path.clone();
        initialized.recent_files = vec![path.clone()];
        let mut steps = Vec::new();
        steps.extend((0..8).map(|_| Step::IdleTimeout));
        steps.push(Step::Input(
            Duration::ZERO,
            key(KeyCode::Char('-'), KeyModifiers::ALT),
        ));
        let script = Script::new(Rc::clone(&output), Rc::clone(&checkpoints), steps);
        let _session = key_input::ScriptSession::start(script).unwrap();
        let before = output.borrow().frames.len();
        let (result, allocations) = crate::alloc_count::count_allocations(|| {
            tui::run_core_loop(&source, None, &mut transport, &mut initialized)
        });
        std::assert_matches!(result.unwrap(), crate::pick::Outcome::Cancelled);
        if pass == 2 {
            assert_eq!(output.borrow().frames.len(), before, "idle turns redrew");
            assert_eq!(allocations, 0, "warm idle turns allocated");
        }
    }
}

super::support::case_tests! { mark_labels_wait_case;
    pending_mark_labels_do_not_retry_and_completion_wakes_loop(false, false);
    stalled_mark_labels_time_out_without_a_result(true, false);
    /// Labels whose deadline passed before the loop's first wait are timed out
    /// in the loop's first pass, which then waits for input alone.
    mark_labels_past_their_deadline_time_out_in_the_first_pass(true, true);
}

fn mark_labels_wait_case(stalled: bool, late: bool, name: &str) {
    if !super::support::isolated(module_path!(), name).0 {
        return;
    }
    let (_fixture, path, source) = document_script_fixture();
    let output = Rc::new(RefCell::new(TestOutput::new()));
    let checkpoints = Rc::new(RefCell::new(Vec::new()));
    let (release, released) = std::sync::mpsc::channel();
    let due = Rc::new(Cell::new(None));
    let step = if stalled {
        Step::MarkDeadline(Rc::clone(&due))
    } else {
        Step::MarkLabels(release.clone())
    };
    let script = Script::new(
        Rc::clone(&output),
        checkpoints,
        [
            step,
            Step::Frame("labels unavailable"),
            Step::Input(
                Duration::from_millis(1),
                key(KeyCode::Char('-'), KeyModifiers::ALT),
            ),
        ],
    );
    let _session = key_input::ScriptSession::start(script).unwrap();
    let mut transport = tui::presenter::UiOutput::memory(output);
    let mut initialized = initialize_document_script(&source, &path, &mut transport);
    let mut picker = tui::mark_picker::MarkPicker::new(
        &initialized.runtime.navigation,
        &source,
        tui::mark_picker::Ring::Global,
    );
    let (started, running) = std::sync::mpsc::channel();
    let work = move |_: &crate::worker::WorkerPermit| {
        started.send(()).unwrap();
        released
            .recv()
            .map_err(|_| "fixture cancelled".to_owned())?;
        Err("fixture failure".to_owned())
    };
    let job = if stalled {
        crate::worker::WorkerJob::spawn_waking_with_deadline(
            "stalled Mark labels",
            Duration::from_millis(100),
            work,
        )
    } else {
        crate::worker::WorkerJob::spawn_waking("gated Mark labels", work)
    };
    due.set(job.result_deadline());
    if late {
        // The slow host's case: the deadline passes before the loop starts.
        let due = due.get().expect("stalled job has a deadline");
        std::thread::sleep(due.saturating_duration_since(Instant::now()));
    }
    picker.label_job = Some(job);
    running.recv_timeout(Duration::from_secs(5)).unwrap();
    initialized.runtime.frame.input.overlay = tui::Overlay::MarkPicker(Box::new(picker));
    let (result, _) =
        tui::run_initialized_core(&source, None, &mut transport, &mut initialized, false);
    drop(release);
    std::assert_matches!(result.unwrap(), crate::pick::Outcome::Cancelled);
}

/// A stalled step's watchdog report names the step even when no test armed
/// the worker pool's start counter (C1301). The child process has a fresh
/// pool, so the counter is unarmed there.
#[test]
fn watchdog_report_names_the_stalled_step_with_an_unarmed_start_counter() {
    if !crate::test_fixtures::run_isolated(
        "tui::tests::loop_harness::watchdog_report_names_the_stalled_step_with_an_unarmed_start_counter",
        |_| {},
    ) {
        return;
    }
    let output = Rc::new(RefCell::new(TestOutput::new()));
    let checkpoints = Rc::new(RefCell::new(Vec::new()));
    let mut script = Script::new(output, checkpoints, [Step::Frame("stalled step")])
        .with_watchdog(Duration::ZERO);
    let report = script.poll(Duration::ZERO).unwrap_err().to_string();
    assert!(
        report.contains("script watchdog expired at Some(Frame(\"stalled step\"))"),
        "{report}"
    );
    assert!(report.contains("(0, None, 0)"), "{report}");
}

#[test]
fn scripted_key_and_click_keep_the_dispatch_owner() {
    use super::support::{assert_trace_command, assert_trace_resources};
    use crate::event_trace::{PointerRegion, Record, ResourceRole};
    use crate::tui::frame_state::{Fixture, session};
    if !super::support::isolated(
        module_path!(),
        "scripted_key_and_click_keep_the_dispatch_owner",
    )
    .0
    {
        return;
    }
    let fixture = Fixture::new("scripted-trace-owner");
    let path = fixture.path("a.org");
    let mut raw = std::fs::read_to_string(&path).unwrap();
    let insert = raw.find("* Alpha 0").unwrap();
    raw.insert_str(insert, "[[file:b.org][Follow target]]\n");
    std::fs::write(&path, &raw).unwrap();
    let click_byte = raw.find("Alpha 1").unwrap();
    let source = crate::document::OutlineDocument::from_source(
        &crate::document::mode::ORG_MODE,
        &raw,
        &path,
    );
    let mut runtime = session(&fixture, 100);
    let (connection, peer) = crate::frontend::test_connection(None);
    let mut service = tui::frontend::Service::new(Arc::clone(&connection.client));
    service.begin("open-test".into(), true);
    runtime.frontend = Some(service);
    let link = tui::FileLink {
        path: fixture.path("b.org"),
        revision: None,
        line: None,
        search: None,
        column: None,
    };
    runtime.navigation.pending_source_open = Some(tui::async_open::OpenJob::start(
        link,
        100,
        30,
        std::sync::Arc::new(crate::tui::keymap::registry::Registry::default()),
    ));
    let trace_capture = TraceCapture::start();
    let output = Rc::new(RefCell::new(TestOutput::new()));
    let script = Script::new(
        Rc::clone(&output),
        Rc::new(RefCell::new(Vec::new())),
        [
            Step::Frame("Beta"),
            Step::Input(Duration::ZERO, key(KeyCode::Char('['), KeyModifiers::NONE)),
            Step::Frame("Alpha"),
            Step::Input(Duration::ZERO, key(KeyCode::Down, KeyModifiers::NONE)),
            Step::Frame("Alpha 1"),
            Step::Click(Duration::ZERO, "Alpha 1", None),
            Step::Frame("Alpha 1"),
            Step::Click(Duration::ZERO, "Follow target", None),
            Step::Frame("Beta"),
            Step::Input(Duration::ZERO, key(KeyCode::Char('-'), KeyModifiers::ALT)),
        ],
    );
    let _script = key_input::ScriptSession::start(script).unwrap();
    let mut transport = tui::presenter::UiOutput::memory(output);
    let mut initialized = tui::bootstrap::Initialized {
        runtime,
        frame_scratch: Default::default(),
        winch: tui::resize_events::WinchFlag::register(),
        start_path: path.clone(),
        root_path: path.parent().unwrap().to_path_buf(),
        recent_files: vec![path.clone()],
        pending_initial_source: None,
        pending_entries: None,
        frontend_uri: None,
        extras: Default::default(),
    };
    tui::run_core_loop(&source, None, &mut transport, &mut initialized).unwrap();
    let replies = controller_replies(connection, peer);
    assert_eq!(replies.len(), 1, "{replies:?}");
    assert_eq!(replies[0]["id"], "open-test");
    assert!(replies[0].get("result").is_some(), "{}", replies[0]);
    let records = trace_capture.records();
    let key_id = records
        .iter()
        .find_map(|record| match record {
            Record::InputKey { id, key } if key.code == KeyCode::Down => Some(*id),
            _ => None,
        })
        .expect("the dispatched down key");
    assert_trace_command(&records, key_id, tui::ViewCommand::LineDown);
    assert_trace_resources(&records, key_id, ResourceRole::OwnerAtDispatch, &path, 1);
    assert!(records.iter().any(|record| matches!(record,
        Record::OwnerMode { id, mode } if *id == key_id && *mode == crate::document::mode::ORG_MODE.name)));
    let clicks: Vec<_> = records
        .iter()
        .filter_map(|record| match record {
            Record::InputMouse { id, mouse }
                if mouse.kind == MouseEventKind::Down(MouseButton::Left) =>
            {
                Some(*id)
            }
            _ => None,
        })
        .collect();
    assert_eq!(clicks.len(), 2);
    let click_id = clicks[0];
    assert_trace_command(&records, click_id, tui::ViewCommand::MouseDragRegion);
    // The pointer target and the named command each retain their dispatch owner.
    assert_trace_resources(&records, click_id, ResourceRole::OwnerAtDispatch, &path, 2);
    assert!(records.iter().any(|record| matches!(record,
        Record::OwnerMode { id, mode } if *id == click_id && *mode == crate::document::mode::ORG_MODE.name)));
    assert!(records.iter().any(|record| matches!(record,
        Record::PointerTarget { id, region: PointerRegion::Contents, point_byte: None, .. } if *id == click_id)));
    assert!(records.iter().any(|record| matches!(record,
        Record::PointerTarget { id, region: PointerRegion::Contents, point_byte: Some(byte), .. } if *id == click_id && *byte == click_byte as u64)));
    let link_id = clicks[1];
    assert_trace_command(&records, link_id, tui::ViewCommand::MouseDragRegion);
    let release_id = records
        .iter()
        .filter_map(|record| match record {
            Record::InputMouse { id, mouse }
                if mouse.kind == MouseEventKind::Up(MouseButton::Left) =>
            {
                Some(*id)
            }
            _ => None,
        })
        .next_back()
        .expect("the link release");
    assert_ne!(release_id, link_id);
    assert_trace_command(&records, release_id, tui::ViewCommand::MouseSetPoint);
    assert_trace_command(&records, release_id, tui::ViewCommand::MouseFollowLink);
    assert_trace_resources(
        &records,
        release_id,
        ResourceRole::OwnerAtDispatch,
        &path,
        2,
    );
    assert_trace_resources(&records, link_id, ResourceRole::OwnerAtDispatch, &path, 3);
    assert_trace_resources(
        &records,
        link_id,
        ResourceRole::PointerTarget,
        std::path::Path::new("file:b.org"),
        1,
    );
    assert!(records.iter().any(|record| matches!(record,
        Record::PointerTarget { id, region: PointerRegion::Link, .. } if *id == link_id)));
}

/// Every reply the controller received, once the viewer has written them all.
fn controller_replies(
    connection: crate::frontend::Connection,
    peer: std::os::unix::net::UnixStream,
) -> Vec<serde_json::Value> {
    use std::io::Read;
    let until = Instant::now() + Duration::from_secs(5);
    while !connection.client.drained() {
        assert!(
            Instant::now() < until,
            "controller replies were not written"
        );
        std::thread::yield_now();
    }
    drop(connection);
    let mut text = String::new();
    (&peer).read_to_string(&mut text).unwrap();
    text.lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .filter(|record| record.get("result").is_some() || record.get("error").is_some())
        .collect()
}

/// Run the document loop with one controller request already admitted.
fn controller_request_case(
    name: &str,
    setup: impl FnOnce(&mut tui::frame_state::SessionRuntime, &tui::frame_state::Fixture),
    steps: Vec<Step>,
) -> Option<(Vec<serde_json::Value>, Rc<RefCell<TestOutput>>)> {
    use crate::tui::frame_state::{Fixture, session};
    if !crate::test_fixtures::run_isolated(name, |_| {}) {
        return None;
    }
    let fixture = Fixture::new(name.rsplit("::").next().unwrap());
    let path = fixture.path("a.org");
    let raw = std::fs::read_to_string(&path).unwrap();
    let source = crate::document::OutlineDocument::from_source(
        &crate::document::mode::ORG_MODE,
        &raw,
        &path,
    );
    let mut runtime = session(&fixture, 100);
    let (connection, peer) = crate::frontend::test_connection(None);
    runtime.frontend = Some(tui::frontend::Service::new(Arc::clone(&connection.client)));
    setup(&mut runtime, &fixture);
    let output = Rc::new(RefCell::new(TestOutput::new()));
    let script = Script::new(Rc::clone(&output), Rc::new(RefCell::new(Vec::new())), steps);
    let _script = key_input::ScriptSession::start(script).unwrap();
    let mut transport = tui::presenter::UiOutput::memory(Rc::clone(&output));
    let mut initialized = tui::bootstrap::Initialized {
        runtime,
        frame_scratch: Default::default(),
        winch: tui::resize_events::WinchFlag::register(),
        start_path: path.clone(),
        root_path: path.parent().unwrap().to_path_buf(),
        recent_files: vec![path.clone()],
        pending_initial_source: None,
        pending_entries: None,
        frontend_uri: None,
        extras: Default::default(),
    };
    tui::run_core_loop(&source, None, &mut transport, &mut initialized).unwrap();
    Some((controller_replies(connection, peer), output))
}

fn quit_key() -> Step {
    Step::Input(Duration::ZERO, key(KeyCode::Char('-'), KeyModifiers::ALT))
}

#[test]
fn controller_open_failure_replies_once_with_the_shown_error() {
    let Some((replies, output)) = controller_request_case(
        "tui::tests::loop_harness::controller_open_failure_replies_once_with_the_shown_error",
        |runtime, fixture| {
            runtime
                .frontend
                .as_mut()
                .unwrap()
                .begin("open-missing".into(), true);
            let link = tui::FileLink {
                path: fixture.path("missing.org"),
                revision: None,
                line: None,
                search: None,
                column: None,
            };
            runtime.navigation.pending_source_open = Some(tui::async_open::OpenJob::start(
                link,
                100,
                30,
                std::sync::Arc::new(crate::tui::keymap::registry::Registry::default()),
            ));
        },
        vec![Step::Frame("Could not open"), quit_key()],
    ) else {
        return;
    };
    assert_eq!(replies.len(), 1, "{replies:?}");
    assert_eq!(replies[0]["id"], "open-missing");
    let error = replies[0]["error"]["message"].as_str().unwrap();
    assert!(error.starts_with("Could not open"), "{error}");
    assert!(
        output
            .borrow()
            .frames
            .last()
            .unwrap()
            .rows
            .iter()
            .any(|row| row.contains("Alpha"))
    );
}

#[test]
fn terminal_input_supersedes_a_pending_controller_open_once() {
    let (cancelled, observed) = std::sync::mpsc::channel();
    let Some((replies, output)) = controller_request_case(
        "tui::tests::loop_harness::terminal_input_supersedes_a_pending_controller_open_once",
        |runtime, _| {
            runtime
                .frontend
                .as_mut()
                .unwrap()
                .begin("open-held".into(), true);
            // The open stays pending until input drops it.
            runtime.navigation.pending_source_open = Some(tui::async_open::OpenJob::spawn(
                "held.org".into(),
                "held open",
                move |permit| {
                    while !permit.cancelled() {
                        std::thread::yield_now();
                    }
                    cancelled.send(()).unwrap();
                    Err("held open cancelled".into())
                },
            ));
        },
        vec![
            Step::Frame("Alpha"),
            Step::Input(Duration::ZERO, key(KeyCode::Down, KeyModifiers::NONE)),
            Step::Frame("Alpha"),
            quit_key(),
        ],
    ) else {
        return;
    };
    observed
        .recv_timeout(Duration::from_secs(5))
        .expect("input cancelled the held open");
    assert_eq!(replies.len(), 1, "{replies:?}");
    assert_eq!(replies[0]["id"], "open-held");
    assert_eq!(
        replies[0]["error"]["message"],
        "superseded by terminal input"
    );
    let output = output.borrow();
    assert!(
        output
            .frames
            .iter()
            .all(|frame| frame.rows.iter().all(|row| !row.contains("held")))
    );
}

#[test]
fn deferred_controller_command_replies_after_dispatch() {
    let Some((replies, _)) = controller_request_case(
        "tui::tests::loop_harness::deferred_controller_command_replies_after_dispatch",
        |runtime, _| {
            runtime
                .frontend
                .as_mut()
                .unwrap()
                .begin("execute-down".into(), false);
            runtime.frame.input.deferred_command = Some(tui::ViewCommand::LineDown.into());
            runtime.frame.input.deferred_event = Some(tui::InputEvent::synthetic(Event::Key(
                KeyEvent::new(KeyCode::Null, KeyModifiers::NONE),
            )));
        },
        vec![Step::Frame("Alpha"), quit_key()],
    ) else {
        return;
    };
    assert_eq!(replies.len(), 1, "{replies:?}");
    assert_eq!(replies[0]["id"], "execute-down");
    // Without the dispatch observation the reply is "command was not dispatched".
    assert!(replies[0].get("result").is_some(), "{}", replies[0]);
}

/// The `c fs view` controller side: it answers the viewer's `fs.resolve` with
/// the physical `file:` URI of each `cards:NAME`, as the card provider does,
/// and returns the reply to its own request.
struct TwoUriController {
    socket: std::os::unix::net::UnixStream,
    reader: std::io::BufReader<std::os::unix::net::UnixStream>,
    root: std::path::PathBuf,
    next: u64,
}

impl TwoUriController {
    fn call(&mut self, method: &str, params: serde_json::Value) -> serde_json::Value {
        use std::io::{BufRead, Write};
        self.next += 1;
        let id = format!("controller:{}", self.next);
        let request = serde_json::json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
        writeln!(self.socket, "{request}").unwrap();
        loop {
            let mut line = String::new();
            assert!(
                self.reader.read_line(&mut line).unwrap() > 0,
                "viewer closed"
            );
            let message: serde_json::Value = serde_json::from_str(&line).unwrap();
            if message["method"] == "fs.resolve" {
                let name = message["params"]["uri"]
                    .as_str()
                    .unwrap()
                    .strip_prefix("cards:")
                    .unwrap();
                let file = format!("file:{}", self.root.join(format!("{name}.org")).display());
                let reply =
                    serde_json::json!({"jsonrpc":"2.0","id":message["id"],"result":{"uri":file}});
                writeln!(self.socket, "{reply}").unwrap();
            } else if message["id"] == id.as_str() {
                return message;
            } else {
                assert!(
                    message.get("method").is_none(),
                    "unexpected request {message}"
                );
            }
        }
    }

    fn snapshot(&mut self) -> serde_json::Value {
        self.call("session.snapshot", serde_json::json!({}))["result"].clone()
    }
}

fn selected_uri(snapshot: &serde_json::Value) -> Option<&str> {
    let selected = &snapshot["frames"][0]["windows"][0]["buffer"];
    snapshot["buffers"]
        .as_array()?
        .iter()
        .find(|buffer| buffer["id"] == *selected)?["uri"]
        .as_str()
}

#[test]
fn controller_opens_two_uris_resolved_to_physical_files() {
    use crate::tui::frame_state::{Fixture, session};
    use std::os::fd::IntoRawFd;
    if !super::support::isolated(
        module_path!(),
        "controller_opens_two_uris_resolved_to_physical_files",
    )
    .0
    {
        return;
    }
    let fixture = Fixture::new("controller-two-uris");
    std::fs::write(fixture.path("c.org"), "* Gamma\nGamma paragraph\n").unwrap();
    let path = fixture.path("a.org");
    let raw = std::fs::read_to_string(&path).unwrap();
    let source = crate::document::OutlineDocument::from_source(
        &crate::document::mode::ORG_MODE,
        &raw,
        &path,
    );
    let (viewer, peer) = std::os::unix::net::UnixStream::pair().unwrap();
    peer.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let connection = crate::frontend::connect(viewer.into_raw_fd()).unwrap();
    let mut runtime = session(&fixture, 100);
    runtime.frontend = Some(tui::frontend::Service::new(Arc::clone(&connection.client)));
    let mut controller = TwoUriController {
        reader: std::io::BufReader::new(peer.try_clone().unwrap()),
        socket: peer,
        root: path.parent().unwrap().to_path_buf(),
        next: 0,
    };
    let first = format!("file:{}", fixture.path("b.org").display());
    let second = format!("file:{}", fixture.path("c.org").display());
    let client = std::thread::spawn(move || {
        let initialized = controller.call(
            "session.initialize",
            serde_json::json!({"version":1,
                "providers":[{"id":"cards","schemes":["cards"],"scopes":["cards:"],
                    "capabilities":["read","resolve","list"]}],
                "limits":{"record_bytes":1048576,"pending_requests":32}}),
        );
        assert!(initialized.get("result").is_some(), "{initialized}");
        // The first URI is ready once the viewer selects it under the
        // address fs.resolve returned; each reply paces the next request.
        let mut ready = None;
        for _ in 0..100_000 {
            let snapshot = controller.snapshot();
            if snapshot["busy"] == false && selected_uri(&snapshot) == Some(first.as_str()) {
                ready = Some(snapshot);
                break;
            }
        }
        let ready = ready.expect("the first URI was installed under its file: address");
        let window = &ready["frames"][0]["windows"][0];
        let opened = controller.call(
            "ui.open",
            serde_json::json!({"session":ready["session"],"connection":ready["connection"],
                "frame":ready["frames"][0]["id"],"window":window["id"],
                "buffer":window["buffer"],"uri":"cards:c"}),
        );
        assert!(opened.get("result").is_some(), "{opened}");
        let after = controller.snapshot();
        let shutdown = controller.call("session.shutdown", serde_json::json!({}));
        (
            selected_uri(&opened["result"]).map(str::to_owned),
            selected_uri(&after).map(str::to_owned),
            shutdown,
        )
    });
    let output = Rc::new(RefCell::new(TestOutput::new()));
    let script = Script::new(
        Rc::clone(&output),
        Rc::new(RefCell::new(Vec::new())),
        [Step::Frame("Gamma"), Step::AwaitExit],
    );
    let _script = key_input::ScriptSession::start(script).unwrap();
    let mut transport = tui::presenter::UiOutput::memory(Rc::clone(&output));
    let mut initialized = tui::bootstrap::Initialized {
        runtime,
        frame_scratch: Default::default(),
        winch: tui::resize_events::WinchFlag::register(),
        start_path: path.clone(),
        root_path: path.parent().unwrap().to_path_buf(),
        recent_files: vec![path.clone()],
        pending_initial_source: None,
        pending_entries: None,
        frontend_uri: Some("cards:b".into()),
        extras: Default::default(),
    };
    tui::run_core_loop(&source, None, &mut transport, &mut initialized).unwrap();
    let (opened, after, shutdown) = client.join().unwrap();
    assert_eq!(opened.as_deref(), Some(second.as_str()));
    assert_eq!(after.as_deref(), Some(second.as_str()));
    assert_eq!(shutdown["result"]["status"], "shutdown", "{shutdown}");
    let output = output.borrow();
    assert!(
        output
            .frames
            .iter()
            .any(|frame| frame.rows.iter().any(|row| row.contains("Beta")))
    );
    drop(connection);
}

#[test]
fn hosted_discovery_returns_to_the_selected_entry() {
    use crate::tui::frame_state::session;
    use std::fs;
    if !super::support::isolated(
        module_path!(),
        "hosted_discovery_returns_to_the_selected_entry",
    )
    .0
    {
        return;
    }
    let fixture = hosted_discovery_fixture();
    for width in [100, 54] {
        let runtime = session(&fixture, width);
        let path = fixture.path("a.org");
        let raw = fs::read_to_string(&path).unwrap();
        let source = crate::document::OutlineDocument::from_source(
            &crate::document::mode::ORG_MODE,
            &raw,
            &path,
        );
        let output = Rc::new(RefCell::new(TestOutput::new()));
        output.borrow_mut().size = (width as u16, 30);
        let checkpoints = Rc::new(RefCell::new(Vec::new()));
        let script = Script::new(
            Rc::clone(&output),
            Rc::clone(&checkpoints),
            hosted_discovery_steps(),
        );
        let _script = key_input::ScriptSession::start(script).unwrap();
        let mut transport = tui::presenter::UiOutput::memory(Rc::clone(&output));
        let mut initialized = tui::bootstrap::Initialized {
            runtime,
            frame_scratch: Default::default(),
            winch: tui::resize_events::WinchFlag::register(),
            start_path: path.clone(),
            root_path: fixture.path(""),
            recent_files: vec![path],
            pending_initial_source: None,
            pending_entries: None,
            frontend_uri: None,
            extras: Default::default(),
        };
        tui::run_core_loop(&source, None, &mut transport, &mut initialized).unwrap();
        assert_hosted_selection(&output, &checkpoints, width);
    }
}

fn hosted_discovery_fixture() -> crate::tui::frame_state::Fixture {
    use std::fs;
    let fixture = crate::tui::frame_state::Fixture::new("hosted-discovery");
    for name in ["choice-alpha", "choice-beta", "zoxide"] {
        fs::create_dir_all(fixture.path(name)).unwrap();
    }
    fs::write(
        fixture.path("zoxide/db.txt"),
        format!(
            "0\t1\t{}\n0\t1\t{}\n",
            fixture.path("choice-alpha").display(),
            fixture.path("choice-beta").display()
        ),
    )
    .unwrap();
    tui::zoxide::capture_startup_settings(Arc::new(tui::zoxide::Settings::from_environment(
        |name| (name == "_ZO_DATA_DIR").then(|| fixture.path("zoxide").into_os_string()),
        Some(fixture.path("")),
    )));
    fixture
}

/// M-z, a query, help through M-x, q back, then a hosted command.
fn hosted_discovery_steps() -> Vec<Step> {
    let mut steps = vec![
        Step::Frame("Alpha"),
        Step::Input(Duration::ZERO, key(KeyCode::Char('z'), KeyModifiers::ALT)),
        Step::Frame("choice-alpha"),
    ];
    steps.extend(
        "alpha"
            .chars()
            .map(|ch| Step::Input(Duration::ZERO, key(KeyCode::Char(ch), KeyModifiers::NONE))),
    );
    steps.extend([
        Step::Frame("Zoxide: alpha"),
        Step::Input(Duration::ZERO, key(KeyCode::Char('x'), KeyModifiers::ALT)),
        Step::Frame("M-x:"),
        Step::Input(
            Duration::ZERO,
            key(KeyCode::Char('g'), KeyModifiers::CONTROL),
        ),
        Step::Frame("Zoxide: alpha"),
    ]);
    steps.extend(named_command_steps("describe-bindings"));
    steps.extend([
        Step::Frame("Title: Help"),
        Step::Input(Duration::ZERO, key(KeyCode::Char('x'), KeyModifiers::ALT)),
        Step::Frame("M-x:"),
        Step::Input(
            Duration::ZERO,
            key(KeyCode::Char('g'), KeyModifiers::CONTROL),
        ),
        Step::Frame("Title: Help"),
    ]);
    steps.extend(named_command_steps("beginning-of-buffer"));
    steps.extend([
        Step::Frame("Title: Help"),
        Step::Input(Duration::ZERO, key(KeyCode::Char('q'), KeyModifiers::NONE)),
        Step::Frame("Zoxide: alpha"),
    ]);
    steps.extend(named_command_steps("directory-refresh"));
    // The quit waits for the `M-x` history write the palette commands
    // started; the write's worker wake ends that wait.
    steps.extend([
        Step::Frame("Zoxide: alpha"),
        Step::Input(Duration::ZERO, key(KeyCode::Char('-'), KeyModifiers::ALT)),
        Step::AwaitExit,
    ]);
    steps
}

fn assert_hosted_selection(
    output: &RefCell<TestOutput>,
    checkpoints: &RefCell<Vec<usize>>,
    width: usize,
) {
    let frames = output.borrow();
    let checkpoints = checkpoints.borrow();
    for index in [2, 4, 11, 13] {
        assert!(
            frames.frames[checkpoints[index]]
                .rows
                .iter()
                .any(|row| row.contains("choice-alpha")),
            "selected entry at width {width}"
        );
    }
}

#[test]
fn hosted_discovery_returns_after_a_symlinked_launch() {
    use std::fs;
    const WIDTH: &str = "PERE_TEST_HOSTED_WIDTH";
    let state =
        crate::test_fixtures::FixtureDir::new(&[("config/empty", b""), ("state/empty", b"")]);
    // Startup installs process-global tracing, so each width launches alone.
    for width in [100, 54] {
        if crate::test_fixtures::run_isolated(
            "tui::tests::loop_harness::hosted_discovery_returns_after_a_symlinked_launch",
            |command| {
                command.env("XDG_CONFIG_HOME", state.path().join("config"));
                command.env("XDG_STATE_HOME", state.path().join("state"));
                command.env(WIDTH, width.to_string());
            },
        ) {
            break;
        }
    }
    let Some(width) = std::env::var(WIDTH).ok() else {
        return;
    };
    let width: usize = width.parse().unwrap();
    let fixture = hosted_discovery_fixture();
    fs::create_dir_all(fixture.path("alias")).unwrap();
    let alias = fixture.path("alias/a.org");
    std::os::unix::fs::symlink(fixture.path("a.org"), &alias).unwrap();
    let raw = fs::read_to_string(&alias).unwrap();
    let source = crate::document::OutlineDocument::from_source(
        &crate::document::mode::ORG_MODE,
        &raw,
        &alias,
    );
    let output = Rc::new(RefCell::new(TestOutput::new()));
    output.borrow_mut().size = (width as u16, 30);
    let checkpoints = Rc::new(RefCell::new(Vec::new()));
    let script = Script::new(
        Rc::clone(&output),
        Rc::clone(&checkpoints),
        hosted_discovery_steps(),
    );
    let _script = key_input::ScriptSession::start(script).unwrap();
    let mut transport = tui::presenter::UiOutput::memory(Rc::clone(&output));
    let mut initialized = initialize_document_script(&source, &alias, &mut transport);
    // The launch spelling stays the visit: startup resolves no alias, so the
    // menu origin and the help return name the file the same way.
    assert_eq!(initialized.start_path, alias);
    assert_eq!(initialized.runtime.navigation.key().0, alias);
    tui::run_core_loop(&source, None, &mut transport, &mut initialized).unwrap();
    assert_hosted_selection(&output, &checkpoints, width);
}

#[test]
fn hosted_picker_paste_is_owned_by_its_entry_host() {
    use crate::tui::frame_state::session;
    use std::fs;
    if !super::support::isolated(
        module_path!(),
        "hosted_picker_paste_is_owned_by_its_entry_host",
    )
    .0
    {
        return;
    }
    let fixture = hosted_discovery_fixture();
    let path = fixture.path("a.org");
    let raw = fs::read_to_string(&path).unwrap();
    let source = crate::document::OutlineDocument::from_source(
        &crate::document::mode::ORG_MODE,
        &raw,
        &path,
    );
    let output = Rc::new(RefCell::new(TestOutput::new()));
    let steps = [
        Step::Frame("Alpha"),
        Step::Input(Duration::ZERO, key(KeyCode::Char('z'), KeyModifiers::ALT)),
        Step::Frame("choice-alpha"),
        Step::Input(Duration::ZERO, Event::Paste("alpha".into())),
        Step::Frame("Zoxide: alpha"),
        Step::Input(
            Duration::ZERO,
            key(KeyCode::Char('l'), KeyModifiers::CONTROL),
        ),
        Step::IdleTimeout,
        quit_key(),
    ];
    let script = Script::new(Rc::clone(&output), Rc::new(RefCell::new(Vec::new())), steps);
    let _script = key_input::ScriptSession::start(script).unwrap();
    let mut transport = tui::presenter::UiOutput::memory(Rc::clone(&output));
    let mut initialized = tui::bootstrap::Initialized {
        runtime: session(&fixture, 100),
        frame_scratch: Default::default(),
        winch: tui::resize_events::WinchFlag::register(),
        start_path: path.clone(),
        root_path: fixture.path(""),
        recent_files: vec![path],
        pending_initial_source: None,
        pending_entries: None,
        frontend_uri: None,
        extras: Default::default(),
    };
    record_effects();
    tui::run_core_loop(&source, None, &mut transport, &mut initialized).unwrap();
    // Paste activates the picker's maps before its host takes the text; C-l
    // in the picker's minibuffer is routed to the picker, not a refresh.
    assert_eq!(
        normalised_turns(),
        [
            &["route"][..],
            &["paste-modes", "entry-event"],
            &["route"],
            &["override-quit"],
        ]
    );
}

#[test]
fn split_palette_admits_the_owner_before_switching_windows() {
    use super::support::{assert_trace_command, assert_trace_resources};
    use crate::event_trace::{Record, ResourceRole};
    use crate::tui::frame_state::{Fixture, WindowChange, session, show};
    use std::time::Duration;
    if !super::support::isolated(
        module_path!(),
        "split_palette_admits_the_owner_before_switching_windows",
    )
    .0
    {
        return;
    }
    let fixture = Fixture::new("split-palette-owner");
    let mut runtime = session(&fixture, 170);
    assert_eq!(
        runtime.run_window_command(tui::ViewCommand::SplitWindowRight),
        WindowChange::Refit
    );
    show(&mut runtime, &fixture, "b.org");
    let before = runtime.navigation.telemetry_path().to_path_buf();
    assert_eq!(before, fixture.path("b.org"));
    let trace_capture = TraceCapture::start();
    let mut steps = vec![Step::Frame("Beta")];
    steps.extend(named_command_steps("other-window"));
    steps.extend([
        Step::Frame("Alpha"),
        Step::Input(Duration::ZERO, key(KeyCode::Char('-'), KeyModifiers::ALT)),
    ]);
    let (initialized, _) = run_session_steps(runtime, &before, steps);
    assert_eq!(
        initialized.runtime.navigation.telemetry_path(),
        fixture.path("a.org")
    );
    let records = trace_capture.records();
    let id = records
        .iter()
        .find_map(|record| match record {
            Record::Command {
                context,
                name: "other-window",
                ..
            } => Some(context.event_id),
            _ => None,
        })
        .expect("palette dispatched other-window");
    assert_trace_command(&records, id, tui::ViewCommand::OtherWindow);
    assert_trace_command(&records, id, tui::ViewCommand::MenuAccept);
    assert_eq!(
        records
            .iter()
            .filter(|record| matches!(record,
        Record::Command { context, .. } if context.event_id == id))
            .count(),
        2
    );
    assert!(records.iter().any(|record| matches!(record,
        Record::OwnerMode { id: event, mode } if *event == id && *mode == crate::document::mode::ORG_MODE.name)));
    // Menu acceptance records the pointer owner separately from the command owner.
    assert_trace_resources(&records, id, ResourceRole::OwnerAtDispatch, &before, 3);
}

/// Steps that run `name` through `M-x`: open the palette, type the name,
/// wait for the palette to show it and accept it.
pub(in crate::tui) fn named_command_steps(name: &'static str) -> Vec<Step> {
    let mut steps = vec![Step::Input(
        Duration::ZERO,
        key(KeyCode::Char('x'), KeyModifiers::ALT),
    )];
    steps.extend(
        name.chars()
            .map(|ch| Step::Input(Duration::ZERO, key(KeyCode::Char(ch), KeyModifiers::NONE))),
    );
    steps.extend([
        Step::Frame(name),
        Step::Input(Duration::ZERO, key(KeyCode::Enter, KeyModifiers::NONE)),
    ]);
    steps
}

/// Run the real loop over a prepared session showing the Org file at
/// `path`, replaying `steps`; returns the session and its frames.
fn run_session_steps(
    runtime: tui::frame_state::SessionRuntime,
    path: &std::path::Path,
    steps: Vec<Step>,
) -> (
    tui::bootstrap::Initialized<'static>,
    Rc<RefCell<TestOutput>>,
) {
    let raw = std::fs::read_to_string(path).unwrap();
    let source =
        crate::document::OutlineDocument::from_source(&crate::document::mode::ORG_MODE, &raw, path);
    let output = Rc::new(RefCell::new(TestOutput::new()));
    let script = Script::new(Rc::clone(&output), Rc::new(RefCell::new(Vec::new())), steps);
    let _script = key_input::ScriptSession::start(script).unwrap();
    let mut transport = tui::presenter::UiOutput::memory(Rc::clone(&output));
    let mut initialized = tui::bootstrap::Initialized {
        runtime,
        frame_scratch: Default::default(),
        winch: tui::resize_events::WinchFlag::register(),
        start_path: path.to_path_buf(),
        root_path: path.parent().unwrap().to_path_buf(),
        recent_files: vec![path.to_path_buf()],
        pending_initial_source: None,
        pending_entries: None,
        frontend_uri: None,
        extras: Default::default(),
    };
    tui::run_core_loop(&source, None, &mut transport, &mut initialized).unwrap();
    (initialized, output)
}

fn last_rows(output: &Rc<RefCell<TestOutput>>) -> Vec<String> {
    let captured = output.borrow();
    let last = captured.frames.last().expect("a frame");
    last.rows
        .iter()
        .map(|row| pere_text::strip_ansi(row))
        .collect()
}

#[test]
fn tree_control_l_reloads_stale_document_and_keeps_selection() {
    if !isolated(
        module_path!(),
        "tree_control_l_reloads_stale_document_and_keeps_selection",
    )
    .0
    {
        return;
    }
    let fixture = Fixture::new("tree-control-l-stale");
    let path = fixture.path("a.org");
    let mut runtime = session(&fixture, 100);
    runtime.navigation.app.enter_tree();
    let tree = runtime.navigation.app.tree_cache.as_mut().unwrap();
    tree.cursor = 32;
    let selected = runtime.navigation.app.source[tree.offsets[32]..]
        .lines()
        .next()
        .unwrap()
        .to_owned();
    let original = fs::read_to_string(&path).unwrap();
    fs::write(&path, format!("* Freshly inserted\n{original}")).unwrap();
    runtime
        .navigation
        .app
        .buffer
        .prepared_document()
        .resource()
        .observe_disk(&DiskState::Missing);
    let steps = vec![
        Step::Frame("Alpha"),
        Step::Input(
            Duration::ZERO,
            key(KeyCode::Char('l'), KeyModifiers::CONTROL),
        ),
        Step::Frame("File reloaded"),
        Step::Input(Duration::ZERO, key(KeyCode::Char('-'), KeyModifiers::ALT)),
    ];
    let (initialized, _) = run_session_steps(runtime, &path, steps);
    let app = &initialized.runtime.navigation.app;
    assert!(app.source.starts_with("* Freshly inserted"));
    let tree = app.tree_cache.as_ref().unwrap();
    assert!(app.tree_visible && tree.state.shown);
    assert_eq!(
        app.source[tree.offsets[tree.cursor]..]
            .lines()
            .next()
            .unwrap(),
        selected
    );
}

#[test]
fn tree_control_l_recenters_fresh_document() {
    if !isolated(module_path!(), "tree_control_l_recenters_fresh_document").0 {
        return;
    }
    let fixture = Fixture::new("tree-control-l-fresh");
    let path = fixture.path("a.org");
    let mut runtime = session(&fixture, 100);
    runtime.navigation.app.enter_tree();
    let tree = runtime.navigation.app.tree_cache.as_mut().unwrap();
    tree.cursor = 32;
    tree.top = 20;
    let steps = vec![
        Step::Frame("Alpha"),
        Step::Input(
            Duration::ZERO,
            key(KeyCode::Char('l'), KeyModifiers::CONTROL),
        ),
        Step::Input(Duration::ZERO, key(KeyCode::Char('-'), KeyModifiers::ALT)),
    ];
    let (initialized, _) = run_session_steps(runtime, &path, steps);
    let tree = initialized
        .runtime
        .navigation
        .app
        .tree_cache
        .as_ref()
        .unwrap();
    assert_eq!(tree.cursor, 32);
    assert_ne!(tree.top, 20);
}

super::support::case_tests! { split_reload_by_name_case;
    /// C1162: `M-x reload-buffer` in a split reloads the changed file, as `C-l`
    /// does: the palette settles the windows it shrank and the link preview it
    /// covered before the command captures them.
    side_by_side_reload_buffer_by_name_shows_the_new_text(tui::ViewCommand::SplitWindowRight, false);
    side_by_side_reload_buffer_by_name_with_link_preview_shows_the_new_text(tui::ViewCommand::SplitWindowRight, true);
    stacked_reload_buffer_by_name_shows_the_new_text(tui::ViewCommand::SplitWindowBelow, false);
    stacked_reload_buffer_by_name_with_link_preview_shows_the_new_text(tui::ViewCommand::SplitWindowBelow, true);
}

fn split_reload_by_name_case(split: tui::ViewCommand, preview: bool, name: &str) {
    use crate::tui::frame_state::{Fixture, WindowChange, session};
    if !super::support::isolated(module_path!(), name).0 {
        return;
    }
    let fixture = Fixture::new(name);
    let path = fixture.path("a.org");
    let link = "See [[file:b.org][the beta link]].\n";
    if preview {
        std::fs::write(&path, format!("* Alpha\n{link}")).unwrap();
    }
    let mut runtime = session(&fixture, 170);
    assert_eq!(runtime.run_window_command(split), WindowChange::Refit);
    let mut steps = vec![Step::Frame("Alpha")];
    if preview {
        steps.extend(named_command_steps("org-link-preview-mode"));
        steps.extend([
            Step::Input(Duration::ZERO, key(KeyCode::Down, KeyModifiers::NONE)),
            Step::Frame("Beta paragraph"),
        ]);
    }
    steps.extend(named_command_steps("reload-buffer"));
    steps.extend([
        Step::Frame("Freshly written heading"),
        Step::Input(Duration::ZERO, key(KeyCode::Char('-'), KeyModifiers::ALT)),
    ]);
    std::fs::write(&path, format!("* Freshly written heading\n{link}")).unwrap();
    let (_, output) = run_session_steps(runtime, &path, steps);
    let rows = last_rows(&output);
    assert!(
        rows.iter()
            .all(|row| !row.contains("Explicit reload failed")),
        "{rows:#?}"
    );
    // Both windows of the split show the new text.
    assert_eq!(
        rows.iter()
            .map(|row| row.matches("Freshly written heading").count())
            .sum::<usize>(),
        2,
        "{rows:#?}"
    );
}

/// C1162: `M-x scroll-up-command` in the top window of a stacked split pages
/// by that window's settled height, exactly as its key (`SPC`) does, not by
/// the height the palette shrank the window to.
#[test]
fn stacked_scroll_up_command_by_name_pages_as_its_key() {
    if !super::support::isolated(
        module_path!(),
        "stacked_scroll_up_command_by_name_pages_as_its_key",
    )
    .0
    {
        return;
    }
    let keyed = stacked_scroll_rows("stacked-scroll-up-key", false);
    let named = stacked_scroll_rows("stacked-scroll-up-name", true);
    // Row 0 is the top window's header; its body continues after Row 012.
    assert!(keyed[1].contains("Row 013"), "{keyed:#?}");
    assert_eq!(named, keyed);
}

fn stacked_scroll_rows(name: &str, by_name: bool) -> Vec<String> {
    use crate::tui::frame_state::{Fixture, WindowChange, session};
    let fixture = Fixture::new(name);
    let path = fixture.path("a.org");
    let text: String = (0..80).map(|row| format!("* Row {row:03}\n")).collect();
    std::fs::write(&path, text).unwrap();
    let mut runtime = session(&fixture, 170);
    assert_eq!(
        runtime.run_window_command(tui::ViewCommand::SplitWindowBelow),
        WindowChange::Refit
    );
    let mut steps = vec![Step::Frame("Row 000")];
    if by_name {
        steps.extend(named_command_steps("scroll-up-command"));
    } else {
        steps.push(Step::Input(
            Duration::ZERO,
            key(KeyCode::Char(' '), KeyModifiers::NONE),
        ));
    }
    steps.extend([
        // Rows from 020 are below both windows until the top one pages.
        Step::Frame("Row 02"),
        Step::Input(Duration::ZERO, key(KeyCode::Char('-'), KeyModifiers::ALT)),
    ]);
    let (_, output) = run_session_steps(runtime, &path, steps);
    // Compare the windows only: the modelines name the fixture directory and
    // the echo row can show the clock, which differ between the two runs.
    let mut rows = last_rows(&output);
    rows.pop();
    rows.retain(|row| !row.contains("pere-windows-"));
    rows
}

#[test]
fn loop_refreshes_screen_and_expires_notice() {
    if !super::support::isolated(module_path!(), "loop_refreshes_screen_and_expires_notice").0 {
        return;
    }
    let (_fixture, path, source) = document_script_fixture();
    let output = Rc::new(RefCell::new(TestOutput::new()));
    let checkpoints = Rc::new(RefCell::new(Vec::new()));
    let mut transport = tui::presenter::UiOutput::memory(Rc::clone(&output));
    let mut initialized = initialize_document_script(&source, &path, &mut transport);
    initialized
        .runtime
        .frame
        .echo
        .notice("Timed notice".to_owned(), Duration::from_secs(60));
    let clock = initialized.runtime.frame.echo.test_clock();
    let expired = Instant::now() + Duration::from_secs(120);
    record_effects();
    let script = Script::new(
        Rc::clone(&output),
        Rc::clone(&checkpoints),
        [
            Step::Frame("Timed notice"),
            Step::EchoClock(Rc::clone(&clock), Some(expired)),
            Step::FrameWithout("Timed notice"),
            Step::EchoClock(clock, None),
            Step::Input(Duration::from_millis(1), Event::Resize(54, 30)),
            Step::Frame("First"),
            Step::Input(Duration::from_millis(2), Event::FocusGained),
            Step::Frame("First"),
            Step::Input(
                Duration::from_millis(3),
                key(KeyCode::Char('l'), KeyModifiers::CONTROL),
            ),
            Step::Frame("First"),
            Step::Input(
                Duration::from_millis(4),
                key(KeyCode::Char('-'), KeyModifiers::ALT),
            ),
        ],
    );
    let _session = key_input::ScriptSession::start(script).unwrap();
    let (result, _) =
        tui::run_initialized_core(&source, None, &mut transport, &mut initialized, false);
    std::assert_matches!(result.unwrap(), crate::pick::Outcome::Cancelled);
    let output = output.borrow();
    let checkpoints = checkpoints.borrow();
    assert!(
        !output.frames[checkpoints[1]]
            .rows
            .iter()
            .any(|row| row.contains("Timed notice"))
    );
    assert_eq!(output.frames[checkpoints[2]].size, (54, 30));
    // Focus and C-l outside a minibuffer refresh the tmux clients before the
    // screen reset; the override quit ends its turn before any later rule.
    assert_eq!(
        normalised_turns(),
        [
            &["resize", "route"][..],
            &["tmux-refresh", "focus", "route"],
            &["tmux-refresh", "refresh", "route"],
            &["override-quit"],
        ]
    );
}

#[test]
fn resize_burst_normalises_each_admitted_resize_once() {
    if !super::support::isolated(
        module_path!(),
        "resize_burst_normalises_each_admitted_resize_once",
    )
    .0
    {
        return;
    }
    let (_fixture, path, source) = document_script_fixture();
    let output = Rc::new(RefCell::new(TestOutput::new()));
    let checkpoints = Rc::new(RefCell::new(Vec::new()));
    let mut transport = tui::presenter::UiOutput::memory(Rc::clone(&output));
    let mut initialized = initialize_document_script(&source, &path, &mut transport);
    record_effects();
    let mut steps = vec![Step::Frame("First")];
    steps.extend([80, 60, 54].map(|width| Step::Input(Duration::ZERO, Event::Resize(width, 30))));
    steps.extend([
        Step::Frame("First"),
        Step::Input(Duration::ZERO, key(KeyCode::Char('-'), KeyModifiers::ALT)),
    ]);
    let script = Script::new(Rc::clone(&output), Rc::clone(&checkpoints), steps);
    let _session = key_input::ScriptSession::start(script).unwrap();
    let (result, _) =
        tui::run_initialized_core(&source, None, &mut transport, &mut initialized, false);
    std::assert_matches!(result.unwrap(), crate::pick::Outcome::Cancelled);
    assert_eq!(
        output.borrow().frames[checkpoints.borrow()[1]].size,
        (54, 30)
    );
    // Routing may absorb later resizes into the burst; each resize the rules
    // see resets the screen once, and none is replayed or held.
    let turns = normalised_turns();
    let (quit, resizes) = turns.split_last().unwrap();
    assert_eq!(quit, &["override-quit"]);
    assert!((1..=3).contains(&resizes.len()), "{turns:?}");
    assert!(
        resizes.iter().all(|turn| turn == &["resize", "route"]),
        "{turns:?}"
    );
}

#[test]
fn wheel_early_exit_keeps_echo_admissions_on_separate_turns() {
    use crate::event_trace::{AttributeValue, Record};
    use crate::tui::frame_state::{Fixture, session};
    use crate::tui::{
        self, LinkPulse, NoticeFade, OutlineDocument, PositionNotice, ViewCommand, window,
    };
    use std::{cell::RefCell, rc::Rc};
    if !super::support::isolated(
        module_path!(),
        "wheel_early_exit_keeps_echo_admissions_on_separate_turns",
    )
    .0
    {
        return;
    }
    let fixture = Fixture::new("echo-wheel-boundary");
    let path = fixture.path("a.org");
    let raw = std::fs::read_to_string(&path).unwrap();
    let source = OutlineDocument::from_source(&crate::document::mode::ORG_MODE, &raw, &path);
    let mut runtime = session(&fixture, 100);
    runtime.run_window_command(ViewCommand::SplitWindowRight);
    let selected = runtime.frame.selection.selected();
    let other = runtime.frame.selection.windows().next(selected).unwrap();
    let due = Instant::now() - Duration::from_secs(4);
    runtime
        .frame
        .input
        .wheel_ramp
        .push(&mut runtime.navigation.pace, 1, 2, due);
    runtime.frame.input.wheel_window = Some(window::MouseTarget::Window(other));
    let echo = &mut runtime.frame.echo;
    let mut pulse = LinkPulse::echo("pulse");
    pulse.started = due;
    echo.pulse = Some(pulse);
    echo.notice = Some(("notice".into(), Some(due)));
    echo.mtime_notice = Some(PositionNotice {
        label: "mtime".into(),
        since: due,
        fade: NoticeFade::Mtime,
    });
    echo.position_notice = Some(PositionNotice {
        label: "position".into(),
        since: due,
        fade: NoticeFade::Position,
    });
    echo.last_mtime_phase = 0;
    echo.last_position_phase = 0;
    let trace_capture = TraceCapture::start();
    let output = Rc::new(RefCell::new(TestOutput::new()));
    let script = Script::new(
        Rc::clone(&output),
        Rc::new(RefCell::new(Vec::new())),
        [Step::Input(
            Duration::ZERO,
            key(KeyCode::Char('-'), KeyModifiers::ALT),
        )],
    );
    let _script = tui::key_input::ScriptSession::start(script).unwrap();
    let mut transport = tui::presenter::UiOutput::memory(output);
    let mut initialized = tui::bootstrap::Initialized {
        runtime,
        frame_scratch: Default::default(),
        winch: tui::resize_events::WinchFlag::register(),
        start_path: path.clone(),
        root_path: path.clone(),
        recent_files: vec![path],
        pending_initial_source: None,
        pending_entries: None,
        frontend_uri: None,
        extras: Default::default(),
    };
    tui::run_core_loop(&source, None, &mut transport, &mut initialized).unwrap();
    let records = trace_capture.records();
    let events: Vec<_> = records
        .iter()
        .filter_map(|record| match record {
            Record::Attribute {
                key: "pere.timer.reason",
                value: AttributeValue::Text(reason),
                ..
            } => Some(*reason),
            Record::Attribute {
                key: "test.turn-boundary",
                ..
            } => Some("turn"),
            _ => None,
        })
        .collect();
    assert_eq!(
        events,
        [
            "echo-pulse-expired",
            "wheel-ramp",
            "turn",
            "mtime-notice-fade",
            "position-notice-fade",
            "turn"
        ]
    );
}

pub(in crate::tui) struct SourceScriptFixture {
    pub(in crate::tui) _fixture: crate::test_fixtures::FixtureDir,
    pub(in crate::tui) path: std::path::PathBuf,
    pub(in crate::tui) source: crate::document::OutlineDocument,
    pub(in crate::tui) job: crate::worker::WorkerJob<tui::SourceView>,
    release: Option<std::sync::mpsc::Sender<()>>,
}

pub(in crate::tui) fn source_script_fixture(
    name: &str,
    contents: &[u8],
    gated: bool,
) -> SourceScriptFixture {
    source_files_fixture(&[(name, contents)], gated)
}

/// The first file opens as the source view; the others sit beside it.
pub(in crate::tui) fn source_files_fixture(
    files: &[(&str, &[u8])],
    gated: bool,
) -> SourceScriptFixture {
    let fixture = crate::test_fixtures::FixtureDir::new(files);
    let path = fixture.path().join(files[0].0);
    let source = crate::document::OutlineDocument::from_projection(
        crate::test_fixtures::CATALOG.fallback(),
        Projection::plain(std::borrow::Cow::Borrowed("")),
    )
    .unwrap();
    let link = tui::FileLink {
        path: path.clone(),
        revision: None,
        line: None,
        search: None,
        column: None,
    };
    let (job, release) = if gated {
        let (job, release) = gated_source_startup(link);
        (job, Some(release))
    } else {
        (
            tui::async_open::prepare_initial_source(link, None, None, 100, 30),
            None,
        )
    };
    SourceScriptFixture {
        _fixture: fixture,
        path,
        source,
        job,
        release,
    }
}

#[test]
fn source_loop_opens_fixture_and_quits() {
    if !super::support::isolated(module_path!(), "source_loop_opens_fixture_and_quits").0 {
        return;
    }
    let SourceScriptFixture {
        _fixture,
        path,
        source,
        job,
        ..
    } = source_script_fixture(
        "sample.rs",
        b"fn sample_function() {\n    let number = 42;\n}\n",
        false,
    );
    let output = Rc::new(RefCell::new(TestOutput::new()));
    let checkpoints = Rc::new(RefCell::new(Vec::new()));
    let script = Script::new(
        Rc::clone(&output),
        Rc::clone(&checkpoints),
        [
            Step::Frame("sample_function"),
            Step::Input(
                Duration::from_millis(1),
                key(KeyCode::Down, KeyModifiers::NONE),
            ),
            Step::Frame("sample_function"),
            Step::Input(
                Duration::from_millis(2),
                key(KeyCode::Char('-'), KeyModifiers::ALT),
            ),
        ],
    );
    let _session = key_input::ScriptSession::start(script).unwrap();
    let mut transport = tui::presenter::UiOutput::memory(Rc::clone(&output));
    let (result, _) = tui::run_core(
        &source,
        &path,
        None,
        false,
        tui::bootstrap::scripted_source_startup(job),
        &mut transport,
        false,
    );
    std::assert_matches!(result.unwrap(), crate::pick::Outcome::Cancelled);
    let output = output.borrow();
    let checkpoints = checkpoints.borrow();
    assert_cursor(
        &output.frames[checkpoints[0]],
        (0, 0),
        "fn sample_function() {",
        'f',
    );
    assert_cursor(
        &output.frames[checkpoints[1]],
        (0, 1),
        "    let number = 42;",
        ' ',
    );
    assert!(output.frames.len() >= 2);
    assert!(
        output
            .frames
            .iter()
            .any(|frame| frame.rows.iter().any(|row| row.contains("sample_function")))
    );
}

// Both providers receive the same physical commands through the real decoder.
fn selected_view_steps(label: &'static str) -> Vec<Step> {
    let k = |ms, code, modifiers| Step::Input(Duration::from_millis(ms), key(code, modifiers));
    vec![
        Step::Frame(label),
        k(1, KeyCode::Down, KeyModifiers::NONE),
        Step::Frame(label),
        k(2, KeyCode::Char('s'), KeyModifiers::CONTROL),
        Step::Frame("Isearch"),
        k(3, KeyCode::Char('a'), KeyModifiers::NONE),
        Step::Frame("Isearch"),
        k(4, KeyCode::Char('l'), KeyModifiers::CONTROL),
        Step::Frame("Isearch"),
        k(5, KeyCode::Char('g'), KeyModifiers::CONTROL),
        Step::Frame(label),
        k(6, KeyCode::Char('t'), KeyModifiers::NONE),
        Step::Frame(label),
        k(7, KeyCode::Char('t'), KeyModifiers::NONE),
        Step::Frame(label),
        Step::Input(
            Duration::from_millis(8),
            Event::Mouse(MouseEvent {
                kind: MouseEventKind::ScrollDown,
                column: 5,
                row: 3,
                modifiers: KeyModifiers::NONE,
            }),
        ),
        Step::Frame(label),
        k(9, KeyCode::Char('c'), KeyModifiers::NONE),
        Step::Frame("Stored:"),
        k(10, KeyCode::Char('-'), KeyModifiers::ALT),
    ]
}

#[test]
fn selected_document_commands_run_through_the_loop() {
    if !super::support::isolated(
        module_path!(),
        "selected_document_commands_run_through_the_loop",
    )
    .0
    {
        return;
    }
    let (_fixture, path, source) = document_script_fixture();
    let output = Rc::new(RefCell::new(TestOutput::new()));
    let checkpoints = Rc::new(RefCell::new(Vec::new()));
    let script = Script::new(
        Rc::clone(&output),
        checkpoints,
        selected_view_steps("First"),
    );
    let _session = key_input::ScriptSession::start(script).unwrap();
    let mut transport = tui::presenter::UiOutput::memory(output);
    let mut initialized = initialize_document_script(&source, &path, &mut transport);
    record_effects();
    let (result, _) =
        tui::run_initialized_core(&source, None, &mut transport, &mut initialized, false);
    std::assert_matches!(result.unwrap(), crate::pick::Outcome::Cancelled);
    assert_selected_view_effects();
}

/// C-l inside the search keeps its search meaning: no refresh or replay.
/// A staged document search may defer C-l and replay it once.
fn assert_selected_view_effects() {
    let turns = normalised_turns();
    let (quit, routed) = turns.split_last().unwrap();
    assert_eq!(quit, &["override-quit"]);
    assert!((9..=10).contains(&routed.len()), "{turns:?}");
    assert!(routed.iter().all(|turn| turn == &["route"]), "{turns:?}");
}

#[test]
fn selected_source_commands_run_through_the_loop() {
    if !super::support::isolated(
        module_path!(),
        "selected_source_commands_run_through_the_loop",
    )
    .0
    {
        return;
    }
    let SourceScriptFixture {
        _fixture,
        path,
        source,
        job,
        ..
    } = source_script_fixture(
        "sample.rs",
        b"fn sample_function() {\n    let banana = 42;\n}\n",
        false,
    );
    let output = Rc::new(RefCell::new(TestOutput::new()));
    let checkpoints = Rc::new(RefCell::new(Vec::new()));
    let script = Script::new(
        Rc::clone(&output),
        checkpoints,
        selected_view_steps("sample_function"),
    );
    let _session = key_input::ScriptSession::start(script).unwrap();
    let mut transport = tui::presenter::UiOutput::memory(output);
    record_effects();
    let (result, _) = tui::run_core(
        &source,
        &path,
        None,
        false,
        tui::bootstrap::scripted_source_startup(job),
        &mut transport,
        false,
    );
    std::assert_matches!(result.unwrap(), crate::pick::Outcome::Cancelled);
    assert_selected_view_effects();
}

fn install_shutdown_probe(runtime: &mut tui::frame_state::SessionRuntime, dir: &std::path::Path) {
    runtime
        .messages
        .enable_disk_log(tui::disk_log::tests::log_with_pending_record(
            dir.to_owned(),
        ));
}

fn gated_source_startup(
    link: tui::FileLink,
) -> (
    crate::worker::WorkerJob<tui::SourceView>,
    std::sync::mpsc::Sender<()>,
) {
    let job = tui::async_open::prepare_initial_source(link, None, None, 100, 30);
    let (release, gate) = std::sync::mpsc::channel();
    let gated = crate::worker::WorkerJob::spawn_waking("gated source", move |permit| {
        loop {
            match gate.recv_timeout(Duration::from_millis(10)) {
                Ok(()) => return job.wait_result(),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) if !permit.cancelled() => {}
                _ => return Err("source gate cancelled".to_owned()),
            }
        }
    });
    (gated, release)
}

#[test]
fn source_startup_holds_bounded_typeahead_across_wake_and_resize() {
    if !super::support::isolated(
        module_path!(),
        "source_startup_holds_bounded_typeahead_across_wake_and_resize",
    )
    .0
    {
        return;
    }
    let text: String = (0..400)
        .map(|n| format!("fn line_{n:03}() {{}}\n"))
        .collect();
    let SourceScriptFixture {
        _fixture,
        path,
        source,
        job,
        release,
    } = source_script_fixture("sample.rs", text.as_bytes(), true);
    let release = release.expect("gated source startup");
    let output = Rc::new(RefCell::new(TestOutput::new()));
    let checkpoints = Rc::new(RefCell::new(Vec::new()));
    let mut steps = Vec::new();
    for n in 0..=tui::MAX_TYPEAHEAD {
        steps.push(Step::Input(
            Duration::ZERO,
            key(KeyCode::Down, KeyModifiers::NONE),
        ));
        if n == 2 {
            steps.push(Step::Worker);
        }
    }
    steps.extend([
        Step::Input(Duration::ZERO, Event::Resize(54, 30)),
        Step::Release(release),
        Step::Frame("line_256"),
        Step::Input(Duration::ZERO, key(KeyCode::Char('-'), KeyModifiers::ALT)),
    ]);
    let script = Script::new(Rc::clone(&output), Rc::clone(&checkpoints), steps);
    let _script = key_input::ScriptSession::start(script).unwrap();
    let mut transport = tui::presenter::UiOutput::memory(Rc::clone(&output));
    let (result, _) = tui::run_core(
        &source,
        &path,
        None,
        false,
        tui::bootstrap::scripted_source_startup(job),
        &mut transport,
        false,
    );
    std::assert_matches!(result.unwrap(), crate::pick::Outcome::Cancelled);
    assert_eq!(transport.size().unwrap(), (54, 30));
    let output = output.borrow();
    let frame = &output.frames[checkpoints.borrow()[0]];
    let cursor = frame.cursor.expect("landed cursor");
    assert!(frame.rows[cursor.1].contains("line_256"));
}

#[test]
fn held_startup_input_resets_the_screen_before_it_waits() {
    if !super::support::isolated(
        module_path!(),
        "held_startup_input_resets_the_screen_before_it_waits",
    )
    .0
    {
        return;
    }
    let text: String = (0..400)
        .map(|n| format!("fn line_{n:03}() {{}}\n"))
        .collect();
    let SourceScriptFixture {
        _fixture,
        path,
        source,
        job,
        release,
    } = source_script_fixture("sample.rs", text.as_bytes(), true);
    let output = Rc::new(RefCell::new(TestOutput::new()));
    let steps = vec![
        Step::Input(Duration::ZERO, key(KeyCode::Down, KeyModifiers::NONE)),
        Step::Input(Duration::ZERO, Event::Resize(54, 30)),
        Step::Input(Duration::ZERO, key(KeyCode::Char('g'), KeyModifiers::NONE)),
        Step::Input(Duration::ZERO, key(KeyCode::Char('e'), KeyModifiers::NONE)),
        Step::Release(release.expect("gated source startup")),
        Step::Frame("line_399"),
        Step::Input(Duration::ZERO, key(KeyCode::Char('-'), KeyModifiers::ALT)),
    ];
    let script = Script::new(Rc::clone(&output), Rc::new(RefCell::new(Vec::new())), steps);
    let _script = key_input::ScriptSession::start(script).unwrap();
    let mut transport = tui::presenter::UiOutput::memory(Rc::clone(&output));
    record_effects();
    let (result, _) = tui::run_core(
        &source,
        &path,
        None,
        false,
        tui::bootstrap::scripted_source_startup(job),
        &mut transport,
        false,
    );
    std::assert_matches!(result.unwrap(), crate::pick::Outcome::Cancelled);
    // A held resize fits the screen first and is not queued; the held keys
    // replay in order once the source opens, then the quit ends the run.
    assert_eq!(
        normalised_turns(),
        [
            &["hold"][..],
            &["resize", "hold"],
            &["hold"],
            &["hold"],
            &["route"],
            &["route"],
            &["route"],
            &["override-quit"],
        ]
    );
}

#[test]
fn initial_source_quit_does_not_wait_for_the_open() {
    if !super::support::isolated(
        module_path!(),
        "initial_source_quit_does_not_wait_for_the_open",
    )
    .0
    {
        return;
    }
    let SourceScriptFixture {
        _fixture,
        path,
        source,
        job,
        release: _release,
    } = source_script_fixture("sample.rs", b"fn source() {}\n", true);
    let output = Rc::new(RefCell::new(TestOutput::new()));
    let script = Script::new(
        Rc::clone(&output),
        Rc::new(RefCell::new(Vec::new())),
        [
            Step::Input(Duration::ZERO, key(KeyCode::Char('q'), KeyModifiers::NONE)),
            Step::AwaitExit,
        ],
    );
    let _script = key_input::ScriptSession::start(script).unwrap();
    let mut transport = tui::presenter::UiOutput::memory(Rc::clone(&output));
    let (result, _) = tui::run_core(
        &source,
        &path,
        None,
        false,
        tui::bootstrap::scripted_source_startup(job),
        &mut transport,
        false,
    );
    std::assert_matches!(result.unwrap(), crate::pick::Outcome::Cancelled);
    assert!(output.borrow().frames.is_empty());
}

#[test]
fn snapshot_hold_cancellation_keeps_later_input_in_order() {
    if !super::support::isolated(
        module_path!(),
        "snapshot_hold_cancellation_keeps_later_input_in_order",
    )
    .0
    {
        return;
    }
    let (_fixture, path, source) = document_script_fixture();
    let output = Rc::new(RefCell::new(TestOutput::new()));
    let checkpoints = Rc::new(RefCell::new(Vec::new()));
    let script = Script::new(
        Rc::clone(&output),
        Rc::clone(&checkpoints),
        [
            Step::Frame("First"),
            Step::Input(Duration::ZERO, key(KeyCode::Down, KeyModifiers::NONE)),
            Step::Worker,
            Step::Input(
                Duration::ZERO,
                key(KeyCode::Char('g'), KeyModifiers::CONTROL),
            ),
            Step::Input(Duration::ZERO, key(KeyCode::Down, KeyModifiers::NONE)),
            Step::Frame("First"),
            Step::Input(Duration::ZERO, key(KeyCode::Char('-'), KeyModifiers::ALT)),
        ],
    );
    let _script = key_input::ScriptSession::start(script).unwrap();
    let mut transport = tui::presenter::UiOutput::memory(Rc::clone(&output));
    let mut initialized = initialize_document_script(&source, &path, &mut transport);
    initialized.runtime.frame.input.snapshot_refresh_pending = true;
    let (result, _) =
        tui::run_initialized_core(&source, None, &mut transport, &mut initialized, false);
    std::assert_matches!(result.unwrap(), crate::pick::Outcome::Cancelled);
    let output = output.borrow();
    let frame = &output.frames[checkpoints.borrow()[1]];
    assert_cursor(frame, (2, 1), "  Body", 'B');
    assert!(!initialized.runtime.frame.input.snapshot_refresh_pending);
}

#[test]
fn launcher_quit_key_waits_while_opening() {
    if !super::support::isolated(module_path!(), "launcher_quit_key_waits_while_opening").0 {
        return;
    }
    let fixture = crate::test_fixtures::FixtureDir::new(&[("sample.org", b"* First\n")]);
    let root = fixture.path().to_owned();
    let source = crate::document::OutlineDocument::from_projection(
        crate::test_fixtures::CATALOG.fallback(),
        Projection::plain(std::borrow::Cow::Borrowed("")),
    )
    .unwrap();
    let launch = tui::entry_view::EntryLaunch {
        mode: &crate::mode::DIRECTORY_MODE,
        invocation_directory: root.clone(),
        root: tui::entry_view::EntryRootStart::Explicit(root.clone()),
        pick_startup: None,
        query: String::new(),
    };
    let options = crate::pick::Options {
        single: true,
        format: crate::pick::Format::Text,
        types: crate::pick::Types::DEFAULT,
        invocation_cwd: root.clone(),
        initial_query: String::new(),
        resume: None,
    };
    let output = Rc::new(RefCell::new(TestOutput::new()));
    let script = Script::new(
        Rc::clone(&output),
        Rc::new(RefCell::new(Vec::new())),
        [
            Step::Input(Duration::ZERO, key(KeyCode::Char('q'), KeyModifiers::NONE)),
            Step::Input(Duration::ZERO, key(KeyCode::Char('-'), KeyModifiers::ALT)),
        ],
    );
    let _script = key_input::ScriptSession::start(script).unwrap();
    let mut transport = tui::presenter::UiOutput::memory(output);
    let mut initialized = tui::bootstrap::initialize(
        &source,
        &root,
        None,
        false,
        tui::bootstrap::scripted_pick_startup(launch, options),
        &mut transport,
    )
    .unwrap();
    // Withhold the real opening from the loop, leaving its seeded launcher pending.
    let _opening = initialized
        .pending_entries
        .take()
        .expect("launcher opening");
    assert!(
        initialized
            .runtime
            .navigation
            .app
            .entries
            .as_ref()
            .unwrap()
            .opening_pending()
    );
    record_effects();
    let (result, _) =
        tui::run_initialized_core(&source, None, &mut transport, &mut initialized, false);
    std::assert_matches!(result.unwrap(), crate::pick::Outcome::Cancelled);
    std::assert_matches!(initialized.runtime.frame.input.typeahead.front(), Some(event)
        if matches!(event.event, Event::Key(key) if key.code == KeyCode::Char('q'))
    );
    // Fresh keys interrupt a pending acceptance before the launcher holds them.
    assert_eq!(
        normalised_turns(),
        [
            &["acceptance-interrupted", "launcher-hold"][..],
            &["acceptance-interrupted", "override-quit"],
        ]
    );
}

fn assert_shutdown(report: tui::disk_log::ShutdownReport, final_quit: bool) {
    assert_eq!(report.unknown, u64::from(final_quit));
    assert_eq!(report.failure, None);
}

super::support::case_tests! { quit_document_case;
    quit_from_document(false, false);
    quit_from_open_picker(true, false);
    quit_last_window(false, true);
}
fn quit_document_case(picker: bool, last_window: bool, name: &str) {
    if !super::support::isolated(module_path!(), name).0 {
        return;
    }
    let fixture = crate::test_fixtures::FixtureDir::new(&[("sample.org", b"* First\nBody\n")]);
    let path = fixture.path().join("sample.org");
    let source = crate::document::OutlineDocument::from_source(
        &crate::document::mode::ORG_MODE,
        "* First\nBody\n",
        &path,
    );
    {
        let output = Rc::new(RefCell::new(TestOutput::new()));
        let checkpoints = Rc::new(RefCell::new(Vec::new()));
        let mut steps = vec![Step::Frame("First")];
        if picker {
            steps.extend([
                Step::Input(
                    Duration::from_millis(1),
                    key(KeyCode::Char('x'), KeyModifiers::NONE),
                ),
                Step::Input(
                    Duration::from_millis(1),
                    key(KeyCode::Char('b'), KeyModifiers::NONE),
                ),
                Step::Frame("Buffers"),
            ]);
        }
        steps.push(Step::Input(
            Duration::from_millis(2),
            if last_window {
                key(KeyCode::Char('q'), KeyModifiers::NONE)
            } else {
                key(KeyCode::Char('-'), KeyModifiers::ALT)
            },
        ));
        let script = Script::new(Rc::clone(&output), Rc::clone(&checkpoints), steps);
        let _session = key_input::ScriptSession::start(script).unwrap();
        let mut transport = tui::presenter::UiOutput::memory(Rc::clone(&output));
        let (result, report) = tui::run_core_with_setup(
            &source,
            &path,
            &mut transport,
            tui::bootstrap::Startup::for_test(),
            true,
            |runtime| install_shutdown_probe(runtime, fixture.path()),
        );
        assert_shutdown(report, true);
        std::assert_matches!(result.unwrap(), crate::pick::Outcome::Cancelled);
        assert_eq!(checkpoints.borrow().len(), if picker { 2 } else { 1 });
    }
}

super::support::case_tests! { standalone_picker_case;
    standalone_picker_accepts(true);
    standalone_picker_cancels(false);
}
super::support::case_tests! { standalone_pick_history_case;
    /// C1164: a standalone pick's result exits through the quit wait. After an
    /// `M-x` command whose history write is held, accepting a match (the
    /// validated result's exit) or `RET` with no match (the synchronous
    /// cancelled exit) shows `Saving…`, and the session exits with its outcome
    /// once the write lands.
    standalone_pick_accept_waits_for_the_history_write(true);
    standalone_pick_empty_accept_waits_for_the_history_write(false);
}
fn standalone_pick_history_case(matching: bool, name: &str) {
    let (child, state) = super::support::isolated(module_path!(), name);
    let history = state.path().join("state/peregrine/command-history");
    if !child {
        assert_eq!(
            std::fs::read_to_string(&history).unwrap(),
            "core/directory-refresh\n"
        );
        return;
    }
    let fixture = crate::test_fixtures::FixtureDir::new(&[("sample.org", b"* First\n")]);
    let root = fixture.path().to_owned();
    let source = crate::document::OutlineDocument::from_projection(
        crate::test_fixtures::CATALOG.fallback(),
        Projection::plain(std::borrow::Cow::Borrowed("")),
    )
    .unwrap();
    let launch = tui::entry_view::EntryLaunch {
        mode: &crate::mode::DIRECTORY_MODE,
        invocation_directory: root.clone(),
        root: tui::entry_view::EntryRootStart::Explicit(root.clone()),
        pick_startup: None,
        query: String::new(),
    };
    let query = if matching { "sample.org" } else { "zzqq" };
    let options = crate::pick::Options {
        single: true,
        format: crate::pick::Format::Text,
        types: crate::pick::Types::DEFAULT,
        invocation_cwd: root.clone(),
        initial_query: query.into(),
        resume: None,
    };
    let output = Rc::new(RefCell::new(TestOutput::new()));
    let checkpoints = Rc::new(RefCell::new(Vec::new()));
    let release = tui::command_history::tests::hold_next_write();
    let mut steps = vec![Step::Frame(query)];
    steps.extend(named_command_steps("directory-refresh"));
    steps.extend([
        Step::Frame(query),
        Step::Input(
            Duration::from_millis(1),
            key(KeyCode::Enter, KeyModifiers::NONE),
        ),
        Step::Frame("Saving…"),
        Step::Release(release),
        Step::AwaitExit,
    ]);
    let script = Script::new(Rc::clone(&output), Rc::clone(&checkpoints), steps);
    let _session = key_input::ScriptSession::start(script).unwrap();
    let mut transport = tui::presenter::UiOutput::memory(Rc::clone(&output));
    let (result, report) = tui::run_core_with_setup(
        &source,
        &root.join(crate::mode::LAUNCHER_NAME),
        &mut transport,
        tui::bootstrap::scripted_pick_startup(launch, options),
        false,
        |runtime| install_shutdown_probe(runtime, fixture.path()),
    );
    assert_shutdown(report, false);
    match (matching, result.unwrap()) {
        (false, crate::pick::Outcome::Cancelled) => {}
        (true, crate::pick::Outcome::Accepted(result)) => {
            assert_eq!(
                result.results,
                vec![crate::pick::PickResult::File {
                    path: root.join("sample.org"),
                }]
            );
        }
        (_, result) => panic!("unexpected picker outcome: {result:?}"),
    }
    assert_eq!(checkpoints.borrow().len(), 4);
}

fn standalone_picker_case(accept: bool, name: &str) {
    if !super::support::isolated(module_path!(), name).0 {
        return;
    }
    let fixture = crate::test_fixtures::FixtureDir::new(&[("sample.org", b"* First\n")]);
    let root = fixture.path().to_owned();
    let source = crate::document::OutlineDocument::from_projection(
        crate::test_fixtures::CATALOG.fallback(),
        Projection::plain(std::borrow::Cow::Borrowed("")),
    )
    .unwrap();
    {
        let launch = tui::entry_view::EntryLaunch {
            mode: &crate::mode::DIRECTORY_MODE,
            invocation_directory: root.clone(),
            root: tui::entry_view::EntryRootStart::Explicit(root.clone()),
            pick_startup: None,
            query: String::new(),
        };
        let options = crate::pick::Options {
            single: true,
            format: crate::pick::Format::Text,
            types: crate::pick::Types::DEFAULT,
            invocation_cwd: root.clone(),
            initial_query: "sample.org".into(),
            resume: None,
        };
        let output = Rc::new(RefCell::new(TestOutput::new()));
        let checkpoints = Rc::new(RefCell::new(Vec::new()));
        let mut steps = vec![Step::Frame("sample.org")];
        if accept {
            steps.extend([
                Step::Input(
                    Duration::ZERO,
                    key(KeyCode::Char('x'), KeyModifiers::CONTROL),
                ),
                Step::Input(Duration::ZERO, key(KeyCode::Char('3'), KeyModifiers::NONE)),
                Step::Frame("This command is unavailable during picking"),
                Step::Input(Duration::ZERO, key(KeyCode::Char('x'), KeyModifiers::ALT)),
                Step::Frame("M-x:"),
            ]);
            steps.extend(
                "directory-refresh".chars().map(|ch| {
                    Step::Input(Duration::ZERO, key(KeyCode::Char(ch), KeyModifiers::NONE))
                }),
            );
            steps.extend([
                Step::Frame("directory-refresh"),
                Step::Input(Duration::ZERO, key(KeyCode::Enter, KeyModifiers::NONE)),
                Step::Frame("sample.org"),
            ]);
        }
        steps.extend([
            Step::Input(
                Duration::from_millis(1),
                if accept {
                    key(KeyCode::Enter, KeyModifiers::NONE)
                } else {
                    key(KeyCode::Char('-'), KeyModifiers::ALT)
                },
            ),
            Step::AwaitExit,
        ]);
        let script = Script::new(Rc::clone(&output), Rc::clone(&checkpoints), steps);
        let _session = key_input::ScriptSession::start(script).unwrap();
        let mut transport = tui::presenter::UiOutput::memory(Rc::clone(&output));
        let (result, report) = tui::run_core_with_setup(
            &source,
            &root.join(crate::mode::LAUNCHER_NAME),
            &mut transport,
            tui::bootstrap::scripted_pick_startup(launch, options),
            false,
            |runtime| install_shutdown_probe(runtime, fixture.path()),
        );
        assert_shutdown(report, false);
        match (accept, result.unwrap()) {
            (false, crate::pick::Outcome::Cancelled) => {}
            (true, crate::pick::Outcome::Accepted(result)) => {
                assert_eq!(
                    result.results,
                    vec![crate::pick::PickResult::File {
                        path: root.join("sample.org"),
                    }]
                );
            }
            (_, result) => panic!("unexpected picker outcome: {result:?}"),
        }
        assert_eq!(checkpoints.borrow().len(), if accept { 5 } else { 1 });
    }
}

super::support::case_tests! { survey_quit_case;
    scripted_loop_waits_for_a_survey_write_before_quitting(false);
    scripted_loop_survives_failed_survey_write(true);
}
fn survey_quit_case(failure: bool, name: &str) {
    use crate::document::mode::survey::Answer;
    use crate::resource::ResourceData;
    use crate::tui::survey::tests::{THREE, answered, block_first};
    use crate::tui::{OutlineDocument, frame_state::SessionRuntime};
    use crossterm::event::{KeyCode, KeyModifiers};
    use std::{cell::RefCell, rc::Rc};

    if !super::support::isolated(module_path!(), name).0 {
        return;
    }
    let fixture = crate::test_fixtures::FixtureDir::new(&[("survey.org", THREE.as_bytes())]);
    let path = fixture.path().join("survey.org");
    let log_dir = fixture.path().join("logs");
    std::fs::create_dir(&log_dir).unwrap();
    let resource = ResourceData::from_file(THREE.as_bytes().to_vec(), None, &path);
    let source =
        OutlineDocument::from_resource(&crate::document::mode::ORG_MODE, resource, &path).unwrap();
    let output = Rc::new(RefCell::new(TestOutput::new()));
    let checkpoints = Rc::new(RefCell::new(Vec::new()));
    let mut transport = crate::tui::presenter::UiOutput::memory(Rc::clone(&output));
    let (result, report) = crate::tui::run_core_with_setup(
        &source,
        &path,
        &mut transport,
        tui::bootstrap::Startup::for_test(),
        true,
        |runtime: &mut SessionRuntime| {
            install_shutdown_probe(runtime, &log_dir);
            runtime
                .messages
                .push_error("survey exit fixture".to_owned());
            let release = block_first(&mut runtime.navigation, failure);
            let mut steps = vec![
                Step::Frame("Questions"),
                Step::Input(
                    Duration::from_millis(1),
                    key(KeyCode::Char('-'), KeyModifiers::ALT),
                ),
                Step::Frame("Saving survey answers"),
                Step::Release(release),
            ];
            if failure {
                steps.push(Step::Frame("Survey write failed"));
                steps.push(Step::Input(
                    Duration::from_millis(2),
                    key(KeyCode::Char('-'), KeyModifiers::ALT),
                ));
            }
            steps.push(Step::AwaitExit);
            let script = Script::new(Rc::clone(&output), Rc::clone(&checkpoints), steps);
            crate::tui::key_input::ScriptSession::start(script).unwrap()
        },
    );
    assert_shutdown(report, true);
    assert!(
        std::fs::read_to_string(log_dir.join("peregrine.jsonl"))
            .unwrap()
            .contains("survey exit fixture")
    );
    std::assert_matches!(result.unwrap(), crate::pick::Outcome::Cancelled);
    assert_eq!(
        std::fs::read_to_string(path).unwrap(),
        if failure {
            THREE.to_owned()
        } else {
            answered(THREE, 0, Some(Answer::Yes))
        }
    );
    assert_eq!(checkpoints.borrow().len(), if failure { 3 } else { 2 });
}

/// C1164: quitting right after an accepted `M-x` command waits for its
/// history write, held running here, so the next session finds the command.
/// The child process runs the session; the parent reads what it left.
#[test]
fn quit_waits_for_the_m_x_history_write() {
    let (child, state) =
        super::support::isolated(module_path!(), "quit_waits_for_the_m_x_history_write");
    let history = state.path().join("state/peregrine/command-history");
    if !child {
        // The child process has exited: the file it left is what the next
        // session reads.
        assert_eq!(
            std::fs::read_to_string(&history).unwrap(),
            "core/beginning-of-buffer\n"
        );
        return;
    }
    let fixture = crate::test_fixtures::FixtureDir::new(&[("sample.org", b"* First\nBody\n")]);
    let path = fixture.path().join("sample.org");
    let source = crate::document::OutlineDocument::from_source(
        &crate::document::mode::ORG_MODE,
        "* First\nBody\n",
        &path,
    );
    let output = Rc::new(RefCell::new(TestOutput::new()));
    let checkpoints = Rc::new(RefCell::new(Vec::new()));
    let release = tui::command_history::tests::hold_next_write();
    let mut steps = vec![Step::Frame("First")];
    steps.extend(named_command_steps("beginning-of-buffer"));
    steps.extend([
        Step::Input(Duration::ZERO, key(KeyCode::Char('-'), KeyModifiers::ALT)),
        Step::Frame("Saving…"),
        Step::Release(release),
        Step::AwaitExit,
    ]);
    let script = Script::new(Rc::clone(&output), Rc::clone(&checkpoints), steps);
    let _session = key_input::ScriptSession::start(script).unwrap();
    let mut transport = tui::presenter::UiOutput::memory(Rc::clone(&output));
    let (result, report) = tui::run_core_with_setup(
        &source,
        &path,
        &mut transport,
        tui::bootstrap::Startup::for_test(),
        true,
        |runtime| install_shutdown_probe(runtime, fixture.path()),
    );
    assert_shutdown(report, true);
    std::assert_matches!(result.unwrap(), crate::pick::Outcome::Cancelled);
    // The document, the palette's match and the save notice were each shown.
    assert_eq!(checkpoints.borrow().len(), 3);
}

#[test]
fn typed_survey_answer_writes_reloads_and_lands_before_quit() {
    use crate::document::mode::survey::Answer;
    use crate::resource::ResourceData;
    use crate::tui::survey::tests::{THREE, answered};
    if !super::support::isolated(
        module_path!(),
        "typed_survey_answer_writes_reloads_and_lands_before_quit",
    )
    .0
    {
        return;
    }
    let fixture = crate::test_fixtures::FixtureDir::new(&[("survey.org", THREE.as_bytes())]);
    let path = fixture.path().join("survey.org");
    let resource = ResourceData::from_file(THREE.as_bytes().to_vec(), None, &path);
    let source = crate::document::OutlineDocument::from_resource(
        &crate::document::mode::ORG_MODE,
        resource,
        &path,
    )
    .unwrap();
    let output = Rc::new(RefCell::new(TestOutput::new()));
    let checkpoints = Rc::new(RefCell::new(Vec::new()));
    let mut transport = tui::presenter::UiOutput::memory(Rc::clone(&output));
    let (result, _) = tui::run_core_with_setup(
        &source,
        &path,
        &mut transport,
        tui::bootstrap::Startup::for_test(),
        true,
        |_| {
            let script = Script::new(
                Rc::clone(&output),
                Rc::clone(&checkpoints),
                [
                    Step::Frame("[0/3]"),
                    Step::Input(Duration::ZERO, key(KeyCode::Char('N'), KeyModifiers::SHIFT)),
                    Step::Input(Duration::ZERO, key(KeyCode::Char('y'), KeyModifiers::NONE)),
                    Step::Frame("[1/3]"),
                    quit_key(),
                    Step::AwaitExit,
                ],
            );
            key_input::ScriptSession::start(script).unwrap()
        },
    );
    std::assert_matches!(result.unwrap(), crate::pick::Outcome::Cancelled);
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        answered(THREE, 0, Some(Answer::Yes))
    );
    let output = output.borrow();
    let landed = &output.frames[checkpoints.borrow()[1]];
    assert!(landed.rows.iter().any(|row| row.contains("[X] one")));
    let cursor = landed.cursor.expect("landed cursor");
    assert!(landed.rows[cursor.1].contains("two"), "{:?}", landed.rows);
}

super::support::case_tests! { input_error_case;
    terminal_loss_reaches_runner_as_input_end(0);
    fatal_input_reaches_runner_as_input_end(1);
    input_failure_reaches_runner_as_error(2);
    forced_signal_quits_the_loop(3);
}
fn input_error_case(kind: u8, name: &str) {
    if !super::support::isolated(module_path!(), name).0 {
        return;
    }
    let fixture = crate::test_fixtures::FixtureDir::new(&[("sample.org", b"* First\n")]);
    let path = fixture.path().join("sample.org");
    let source = crate::document::OutlineDocument::from_source(
        &crate::document::mode::ORG_MODE,
        "* First\n",
        &path,
    );
    let output = Rc::new(RefCell::new(TestOutput::new()));
    let checkpoints = Rc::new(RefCell::new(Vec::new()));
    let _signals = (kind == 3).then(tui::fatal_signal::FatalSignals::register);
    let script = Script::new(
        Rc::clone(&output),
        Rc::clone(&checkpoints),
        [
            Step::Frame("First"),
            if kind == 3 {
                Step::Signal
            } else {
                Step::Error(kind)
            },
            Step::AwaitExit,
        ],
    );
    let _session = key_input::ScriptSession::start(script).unwrap();
    let mut transport = tui::presenter::UiOutput::memory(output);
    let (result, report) = tui::run_core_with_setup(
        &source,
        &path,
        &mut transport,
        tui::bootstrap::Startup::for_test(),
        true,
        |runtime| install_shutdown_probe(runtime, fixture.path()),
    );
    if kind == 3 {
        std::assert_matches!(result.unwrap(), crate::pick::Outcome::Cancelled);
    } else {
        let error = result.unwrap_err();
        assert_eq!(key_input::is_input_ended(&error), kind != 2);
        match kind {
            0 => std::assert_matches!(
                error
                    .get_ref()
                    .and_then(|error| error.downcast_ref::<key_input::InputEnded>()),
                Some(key_input::InputEnded::TerminalLost)
            ),
            1 => std::assert_matches!(
                error
                    .get_ref()
                    .and_then(|error| error.downcast_ref::<key_input::InputEnded>()),
                Some(key_input::InputEnded::FatalSignal)
            ),
            _ => assert_eq!(error.to_string(), "injected input failure"),
        }
    }
    assert_shutdown(report, true);
    assert_eq!(checkpoints.borrow().len(), 1);
}

#[test]
fn external_shutdown_after_failed_survey_wait_keeps_processing() {
    use crate::resource::ResourceData;
    use crate::tui::survey::tests::{THREE, block_first, expire_pending_quit};
    if !super::support::isolated(
        module_path!(),
        "external_shutdown_after_failed_survey_wait_keeps_processing",
    )
    .0
    {
        return;
    }
    let fixture = crate::test_fixtures::FixtureDir::new(&[("survey.org", THREE.as_bytes())]);
    let path = fixture.path().join("survey.org");
    let resource = ResourceData::from_file(THREE.as_bytes().to_vec(), None, &path);
    let source = crate::document::OutlineDocument::from_resource(
        &crate::document::mode::ORG_MODE,
        resource,
        &path,
    )
    .unwrap();
    let output = Rc::new(RefCell::new(TestOutput::new()));
    let checkpoints = Rc::new(RefCell::new(Vec::new()));
    let mut transport = tui::presenter::UiOutput::memory(Rc::clone(&output));
    let (result, report) = tui::run_core_with_setup(
        &source,
        &path,
        &mut transport,
        tui::bootstrap::Startup::for_test(),
        true,
        |runtime| {
            install_shutdown_probe(runtime, fixture.path());
            let release = block_first(&mut runtime.navigation, false);
            expire_pending_quit(runtime);
            let (connection, peer) = crate::frontend::test_connection(None);
            let mut service = tui::frontend::Service::new(Arc::clone(&connection.client));
            service.shutdown_deadline = Some(Instant::now());
            runtime.frontend = Some(service);
            let script = Script::new(
                Rc::clone(&output),
                Rc::clone(&checkpoints),
                [
                    Step::Frame("timed out"),
                    Step::Release(release),
                    Step::Input(
                        Duration::from_millis(1),
                        key(KeyCode::Char('-'), KeyModifiers::ALT),
                    ),
                    Step::AwaitExit,
                ],
            );
            (
                key_input::ScriptSession::start(script).unwrap(),
                connection,
                peer,
            )
        },
    );
    std::assert_matches!(result.unwrap(), crate::pick::Outcome::Cancelled);
    assert_shutdown(report, true);
    assert_eq!(checkpoints.borrow().len(), 1);
    assert!(std::fs::read_to_string(path).unwrap().contains("[X] one"));
}

#[test]
fn initial_source_open_failure_reaches_runner() {
    if !super::support::isolated(module_path!(), "initial_source_open_failure_reaches_runner").0 {
        return;
    }
    let fixture = crate::test_fixtures::FixtureDir::new(&[("existing", b"")]);
    let path = fixture.path().join("missing.rs");
    let source = crate::document::OutlineDocument::from_projection(
        crate::test_fixtures::CATALOG.fallback(),
        Projection::plain(std::borrow::Cow::Borrowed("")),
    )
    .unwrap();
    let link = tui::FileLink {
        path: path.clone(),
        revision: None,
        line: None,
        search: None,
        column: None,
    };
    let job = tui::async_open::prepare_initial_source(link, None, None, 100, 30);
    let output = Rc::new(RefCell::new(TestOutput::new()));
    let checkpoints = Rc::new(RefCell::new(Vec::new()));
    let script = Script::new(Rc::clone(&output), checkpoints, [Step::AwaitExit]);
    let _session = key_input::ScriptSession::start(script).unwrap();
    let mut transport = tui::presenter::UiOutput::memory(output);
    let (result, report) = tui::run_core_with_setup(
        &source,
        &path,
        &mut transport,
        tui::bootstrap::scripted_source_startup(job),
        true,
        |runtime| install_shutdown_probe(runtime, fixture.path()),
    );
    let error = result.unwrap_err();
    assert!(!key_input::is_input_ended(&error));
    assert_eq!(error.kind(), io::ErrorKind::Other);
    assert!(error.to_string().contains("No such file"));
    assert_shutdown(report, true);
}

#[test]
fn directory_loop_consumes_replaced_target_before_preview_click() {
    if !super::support::isolated(
        module_path!(),
        "directory_loop_consumes_replaced_target_before_preview_click",
    )
    .0
    {
        return;
    }
    let fixture = crate::test_fixtures::FixtureDir::new(&[
        ("origin.org", b"* Origin\n"),
        ("alpha.org", b"* Alpha payload\n"),
        ("beta.org", b"* Beta payload\nBody line.\n"),
    ]);
    let path = fixture.path().join("origin.org");
    let source = crate::document::OutlineDocument::from_source(
        &crate::document::mode::ORG_MODE,
        "* Origin\n",
        &path,
    );
    let output = Rc::new(RefCell::new(TestOutput::new()));
    output.borrow_mut().size = (54, 30);
    let checkpoints = Rc::new(RefCell::new(Vec::new()));
    let script = Script::new(
        Rc::clone(&output),
        Rc::clone(&checkpoints),
        [
            Step::Frame("Origin"),
            Step::Input(
                Duration::from_millis(1),
                key(KeyCode::Char('x'), KeyModifiers::NONE),
            ),
            Step::Input(
                Duration::from_millis(1),
                key(KeyCode::Char('d'), KeyModifiers::NONE),
            ),
            Step::Frame("alpha.org"),
            Step::Click(Duration::from_millis(2), "alpha.org", Some(3)),
            Step::Frame("Alpha payload"),
            Step::Input(
                Duration::from_millis(3),
                key(KeyCode::Char('b'), KeyModifiers::NONE),
            ),
            Step::Input(
                Duration::from_millis(3),
                key(KeyCode::Char('e'), KeyModifiers::NONE),
            ),
            Step::Input(
                Duration::from_millis(3),
                key(KeyCode::Char('t'), KeyModifiers::NONE),
            ),
            Step::Input(
                Duration::from_millis(3),
                key(KeyCode::Char('a'), KeyModifiers::NONE),
            ),
            Step::Frame("Beta payload"),
            Step::RepeatClick(Duration::from_millis(4)),
            Step::Frame("beta.org"),
            Step::IdleTimeout,
            Step::IdleTimeout,
            Step::IdleTimeout,
            Step::Input(
                Duration::from_millis(5),
                key(KeyCode::Char('-'), KeyModifiers::ALT),
            ),
        ],
    );
    let _session = key_input::ScriptSession::start(script).unwrap();
    let mut transport = tui::presenter::UiOutput::memory(Rc::clone(&output));
    let mut initialized = tui::bootstrap::initialize(
        &source,
        &path,
        None,
        false,
        tui::bootstrap::Startup::for_test(),
        &mut transport,
    )
    .unwrap();
    let (result, _) =
        tui::run_initialized_core(&source, None, &mut transport, &mut initialized, false);
    std::assert_matches!(result.unwrap(), crate::pick::Outcome::Cancelled);
    assert_eq!(
        initialized.runtime.navigation.current_path.file_name(),
        Some(std::ffi::OsStr::new("*directory*.org"))
    );
    let output = output.borrow();
    let last = output.frames.last().unwrap();
    assert!(last.rows.iter().any(|row| row.contains("Search: beta")));
    assert!(last.rows.iter().any(|row| row.contains("beta.org")));
}

super::support::case_tests! { palette_cursor_case;
    palette_cursor_after_source_search_wide(100, "\n", None);
    palette_cursor_after_source_search_phone(54, "\n", None);
    palette_cursor_after_source_search_crlf_wide(100, "\r\n", None);
    palette_cursor_after_source_search_crlf_phone(54, "\r\n", None);
    c1030_palette_cursor_after_source_search_resized(100, "\n", Some(54));
}

fn palette_cursor_case(width: u16, newline: &str, resized: Option<u16>, name: &str) {
    if super::support::isolated(module_path!(), name).0 {
        palette_cursor_after_source_search(width, newline, resized);
    }
}

fn palette_cursor_after_source_search(width: u16, newline: &str, resized: Option<u16>) {
    let text = format!(
        "\tprintln(\"horizontal_{}\") // END界{newline}",
        "x".repeat(180)
    );
    {
        let SourceScriptFixture {
            _fixture,
            path,
            source,
            job,
            ..
        } = source_script_fixture("horizontal.go", text.as_bytes(), false);
        let output = Rc::new(RefCell::new(TestOutput::new()));
        output.borrow_mut().size = (width, 30);
        let mut steps = vec![Step::Frame("horizontal")];
        steps.extend(named_command_steps("toggle-line-wrap"));
        steps.extend([
            Step::Frame("horizontal"),
            Step::Input(
                Duration::ZERO,
                key(KeyCode::Char('s'), KeyModifiers::CONTROL),
            ),
        ]);
        steps.extend(
            "horizontal"
                .chars()
                .map(|ch| Step::Input(Duration::ZERO, key(KeyCode::Char(ch), KeyModifiers::NONE))),
        );
        steps.extend([
            Step::Frame("horizontal"),
            Step::Input(Duration::ZERO, key(KeyCode::Enter, KeyModifiers::NONE)),
            Step::Frame("horizontal"),
            Step::Input(Duration::ZERO, key(KeyCode::Char('x'), KeyModifiers::ALT)),
        ]);
        steps.extend(
            "core/end-of-line"
                .chars()
                .map(|ch| Step::Input(Duration::ZERO, key(KeyCode::Char(ch), KeyModifiers::NONE))),
        );
        steps.push(Step::Frame("end-of-line"));
        if let Some(width) = resized {
            steps.push(Step::Input(Duration::ZERO, Event::Resize(width, 30)));
            steps.push(Step::Frame("end-of-line"));
        }
        steps.extend([
            Step::Input(Duration::ZERO, key(KeyCode::Enter, KeyModifiers::NONE)),
            Step::Frame("END界"),
            Step::Input(
                Duration::ZERO,
                key(KeyCode::Char('a'), KeyModifiers::CONTROL),
            ),
            Step::Frame("horizontal"),
            Step::Input(
                Duration::ZERO,
                key(KeyCode::Char('e'), KeyModifiers::CONTROL),
            ),
            Step::Frame("END界"),
            Step::Input(
                Duration::ZERO,
                key(KeyCode::Char('a'), KeyModifiers::CONTROL),
            ),
            Step::Frame("horizontal"),
            Step::Input(
                Duration::ZERO,
                key(KeyCode::Char('f'), KeyModifiers::CONTROL),
            ),
            Step::Frame("horizontal"),
        ]);
        for (name, undo, direct) in [
            ("backward-char", 'f', 'b'),
            ("forward-char", 'b', 'f'),
            ("beginning-of-line", 'f', 'a'),
        ] {
            steps.extend(named_command_steps(name));
            steps.extend([
                Step::Frame("horizontal"),
                Step::Input(
                    Duration::ZERO,
                    key(KeyCode::Char(undo), KeyModifiers::CONTROL),
                ),
                Step::Frame("horizontal"),
                Step::Input(
                    Duration::ZERO,
                    key(KeyCode::Char(direct), KeyModifiers::CONTROL),
                ),
                Step::Frame("horizontal"),
            ]);
        }
        for (prefix, label) in [(false, "M-x"), (true, "Buffers")] {
            if prefix {
                steps.push(Step::Input(
                    Duration::ZERO,
                    key(KeyCode::Char('x'), KeyModifiers::CONTROL),
                ));
                steps.push(Step::Input(
                    Duration::ZERO,
                    key(KeyCode::Char('b'), KeyModifiers::NONE),
                ));
            } else {
                steps.push(Step::Input(
                    Duration::ZERO,
                    key(KeyCode::Char('x'), KeyModifiers::ALT),
                ));
            }
            steps.extend([
                Step::Frame(label),
                Step::Input(
                    Duration::ZERO,
                    key(KeyCode::Char('g'), KeyModifiers::CONTROL),
                ),
                Step::Input(
                    Duration::ZERO,
                    key(KeyCode::Char('f'), KeyModifiers::CONTROL),
                ),
                Step::Frame("horizontal"),
                Step::Input(
                    Duration::ZERO,
                    key(KeyCode::Char('b'), KeyModifiers::CONTROL),
                ),
                Step::Frame("horizontal"),
                Step::Input(
                    Duration::ZERO,
                    key(KeyCode::Char('f'), KeyModifiers::CONTROL),
                ),
                Step::Frame("horizontal"),
            ]);
        }
        steps.push(Step::Input(
            Duration::ZERO,
            key(KeyCode::Char('-'), KeyModifiers::ALT),
        ));
        let checkpoints = Rc::new(RefCell::new(Vec::new()));
        let script = Script::new(Rc::clone(&output), Rc::clone(&checkpoints), steps);
        let _script = key_input::ScriptSession::start(script).unwrap();
        let mut transport = tui::presenter::UiOutput::memory(Rc::clone(&output));
        let (result, _) = tui::run_core(
            &source,
            &path,
            None,
            false,
            tui::bootstrap::scripted_source_startup(job),
            &mut transport,
            false,
        );
        result.unwrap();
        let captured = output.borrow();
        let checkpoints = checkpoints.borrow();
        let prompt_index = checkpoints[checkpoints.len() - 26];
        let palette_index = checkpoints[checkpoints.len() - 25];
        assert_eq!(
            palette_index,
            prompt_index + 1,
            "no intermediate command frame at width {width}"
        );
        let palette = &captured.frames[palette_index];
        assert_eq!(palette.size.0, usize::from(resized.unwrap_or(width)));
        let direct = &captured.frames[checkpoints[checkpoints.len() - 23]];
        assert_eq!(
            palette.cursor, direct.cursor,
            "end-of-line cursor at width {width}"
        );
        assert!(
            palette.cursor.is_some(),
            "end-of-line cursor at width {width}"
        );
        assert_eq!(
            palette.rows, direct.rows,
            "end-of-line frame at width {width}"
        );
        for group in 0..3 {
            let base = checkpoints.len() - 20 + group * 4;
            let palette = &captured.frames[checkpoints[base + 1]];
            let direct = &captured.frames[checkpoints[base + 3]];
            assert_eq!(
                palette.cursor, direct.cursor,
                "motion {group} at width {width}"
            );
        }
        for group in 0..2 {
            let base = checkpoints.len() - 8 + group * 4;
            let after_cancel = &captured.frames[checkpoints[base + 1]];
            let direct = &captured.frames[checkpoints[base + 3]];
            assert_eq!(
                after_cancel.cursor, direct.cursor,
                "cancelled overlay {group} at width {width}"
            );
        }
    }
}

#[test]
fn document_palette_cursor_matches_binding() {
    if !super::support::isolated(module_path!(), "document_palette_cursor_matches_binding").0 {
        return;
    }
    let (_fixture, path, source) = document_script_fixture();
    let output = Rc::new(RefCell::new(TestOutput::new()));
    output.borrow_mut().size = (54, 30);
    let checkpoints = Rc::new(RefCell::new(Vec::new()));
    let mut steps = vec![Step::Frame("First")];
    steps.extend(named_command_steps("forward-char"));
    steps.extend([
        Step::Frame("First"),
        Step::Input(
            Duration::ZERO,
            key(KeyCode::Char('b'), KeyModifiers::CONTROL),
        ),
        Step::Frame("First"),
        Step::Input(
            Duration::ZERO,
            key(KeyCode::Char('f'), KeyModifiers::CONTROL),
        ),
        Step::Frame("First"),
    ]);
    steps.extend(named_command_steps("next-line"));
    steps.extend([
        Step::Frame("First"),
        Step::Input(Duration::ZERO, key(KeyCode::Up, KeyModifiers::NONE)),
        Step::Frame("First"),
        Step::Input(Duration::ZERO, key(KeyCode::Down, KeyModifiers::NONE)),
        Step::Frame("First"),
        Step::Input(Duration::ZERO, key(KeyCode::Char('-'), KeyModifiers::ALT)),
    ]);
    let script = Script::new(Rc::clone(&output), Rc::clone(&checkpoints), steps);
    let _script = key_input::ScriptSession::start(script).unwrap();
    let mut transport = tui::presenter::UiOutput::memory(Rc::clone(&output));
    let mut initialized = initialize_document_script(&source, &path, &mut transport);
    let (result, _) =
        tui::run_initialized_core(&source, None, &mut transport, &mut initialized, false);
    result.unwrap();
    let output = output.borrow();
    let checkpoints = checkpoints.borrow();
    assert_ne!(
        output.frames[checkpoints[0]].cursor,
        output.frames[checkpoints[2]].cursor
    );
    assert_eq!(
        output.frames[checkpoints[2]].cursor,
        output.frames[checkpoints[4]].cursor
    );
    assert_ne!(
        output.frames[checkpoints[4]].cursor,
        output.frames[checkpoints[6]].cursor
    );
    assert_eq!(
        output.frames[checkpoints[6]].cursor,
        output.frames[checkpoints[8]].cursor
    );
}

// Each executor group runs by key and by M-x through the real loop, and each
// command is admitted once with its own event.
#[test]
fn executor_groups_run_by_key_and_by_name() {
    use crate::event_trace::Record;
    use crate::tui::frame_state::{Fixture, session};
    if !super::support::isolated(module_path!(), "executor_groups_run_by_key_and_by_name").0 {
        return;
    }
    let fixture = Fixture::new("executor-groups");
    let runtime = session(&fixture, 100);
    let path = fixture.path("a.org");
    let raw = std::fs::read_to_string(&path).unwrap();
    let source = crate::document::OutlineDocument::from_source(
        &crate::document::mode::ORG_MODE,
        &raw,
        &path,
    );
    let trace_capture = TraceCapture::start();
    let output = Rc::new(RefCell::new(TestOutput::new()));
    let press = |code, modifiers| Step::Input(Duration::ZERO, key(code, modifiers));
    let named = |name: &str, frame: &'static str| {
        let mut steps = vec![press(KeyCode::Char('x'), KeyModifiers::ALT)];
        steps.extend(
            name.chars()
                .map(|ch| press(KeyCode::Char(ch), KeyModifiers::NONE)),
        );
        steps.push(Step::Frame("M-x"));
        steps.push(press(KeyCode::Enter, KeyModifiers::NONE));
        steps.push(Step::Frame(frame));
        steps
    };
    let mut steps = vec![
        Step::Frame("Alpha"),
        // Window group by key, then by name.
        press(KeyCode::Char('x'), KeyModifiers::CONTROL),
        press(KeyCode::Char('3'), KeyModifiers::NONE),
        Step::Frame("Alpha"),
    ];
    steps.extend(named("delete-other-windows", "Alpha"));
    // Diagnostics and generated buffers by name; buffer kill by key.
    steps.extend(named("toggle-damage-overlay", "Damage overlay: differ"));
    steps.extend(named("describe-bindings", "*help*"));
    steps.extend([
        press(KeyCode::Char('q'), KeyModifiers::NONE),
        Step::FrameWithout("*help*"),
    ]);
    // View group by name and by key.
    steps.extend(named("next-line", "Alpha"));
    steps.extend([
        press(KeyCode::Down, KeyModifiers::NONE),
        Step::Frame("Alpha"),
        press(KeyCode::Char('-'), KeyModifiers::ALT),
    ]);
    let script = Script::new(Rc::clone(&output), Rc::new(RefCell::new(Vec::new())), steps);
    let _script = key_input::ScriptSession::start(script).unwrap();
    let mut transport = tui::presenter::UiOutput::memory(output);
    let mut initialized = tui::bootstrap::Initialized {
        runtime,
        frame_scratch: Default::default(),
        winch: tui::resize_events::WinchFlag::register(),
        start_path: path.clone(),
        root_path: fixture.path(""),
        recent_files: vec![path.clone()],
        pending_initial_source: None,
        pending_entries: None,
        frontend_uri: None,
        extras: Default::default(),
    };
    let outcome = tui::run_core_loop(&source, None, &mut transport, &mut initialized).unwrap();
    std::assert_matches!(outcome, crate::pick::Outcome::Cancelled);
    let runtime = &initialized.runtime;
    assert_eq!(runtime.frame.selection.windows().len(), 1);
    assert_eq!(runtime.navigation.telemetry_path(), path);
    // Two line motions, by name and by key, moved point from the top.
    assert_eq!(runtime.navigation.app.cursor, 2);
    let records = trace_capture.records();
    for (command, admissions) in [
        (tui::ViewCommand::SplitWindowRight, 1),
        (tui::ViewCommand::DeleteOtherWindows, 1),
        (tui::ViewCommand::ToggleDamageOverlay, 1),
        (tui::ViewCommand::Help, 1),
        (tui::ViewCommand::KillBuffer, 1),
        (tui::ViewCommand::LineDown, 2),
    ] {
        let identity = command.identity();
        let ids: Vec<_> = records
            .iter()
            .filter_map(|record| match record {
                Record::Command { context, name, .. } if *name == identity.short => {
                    Some(context.event_id)
                }
                _ => None,
            })
            .collect();
        assert_eq!(ids.len(), admissions, "{command:?} admissions");
        for id in ids {
            super::support::assert_trace_command(&records, id, command);
        }
    }
}

// The zoxide jump from a document, from its own hosted menu and from a
// directory listing, and the hosted menu's commands: editing runs in the host,
// and cancel and accept complete the menu.
#[test]
fn hosted_zoxide_commands_and_the_jump_run_through_the_executor() {
    use crate::event_trace::Record;
    use crate::tui::frame_state::{Fixture, session};
    use std::fs;
    if !super::support::isolated(
        module_path!(),
        "hosted_zoxide_commands_and_the_jump_run_through_the_executor",
    )
    .0
    {
        return;
    }
    let fixture = Fixture::new("hosted-zoxide-commands");
    for name in ["choice-alpha", "choice-beta", "zoxide"] {
        fs::create_dir_all(fixture.path(name)).unwrap();
    }
    fs::write(
        fixture.path("zoxide/db.txt"),
        format!(
            "0\t1\t{}\n0\t1\t{}\n",
            fixture.path("choice-alpha").display(),
            fixture.path("choice-beta").display()
        ),
    )
    .unwrap();
    tui::zoxide::capture_startup_settings(Arc::new(tui::zoxide::Settings::from_environment(
        |name| (name == "_ZO_DATA_DIR").then(|| fixture.path("zoxide").into_os_string()),
        Some(fixture.path("")),
    )));
    let trace_capture = TraceCapture::start();
    let press = |code, modifiers| Step::Input(Duration::ZERO, key(code, modifiers));
    let typed = |text: &str| {
        text.chars()
            .map(|ch| press(KeyCode::Char(ch), KeyModifiers::NONE))
            .collect::<Vec<_>>()
    };
    for width in [100, 54] {
        let runtime = session(&fixture, width);
        let path = fixture.path("a.org");
        let raw = fs::read_to_string(&path).unwrap();
        let source = crate::document::OutlineDocument::from_source(
            &crate::document::mode::ORG_MODE,
            &raw,
            &path,
        );
        let output = Rc::new(RefCell::new(TestOutput::new()));
        output.borrow_mut().size = (width as u16, 30);
        let mut steps = vec![
            Step::Frame("Alpha"),
            press(KeyCode::Char('z'), KeyModifiers::ALT),
            Step::Frame("choice-alpha"),
        ];
        steps.extend(typed("beta"));
        steps.extend([
            Step::Frame("Zoxide: beta"),
            // Hosted editing (checkpoint 3).
            press(KeyCode::Backspace, KeyModifiers::NONE),
            Step::Frame("Zoxide: bet"),
            press(KeyCode::Backspace, KeyModifiers::NONE),
            Step::FrameWithout("Zoxide: bet"),
            // The jump from its own menu starts a fresh query (checkpoint 5).
            press(KeyCode::Char('z'), KeyModifiers::ALT),
            Step::FrameWithout("Zoxide: be"),
            // Cancel returns to the document (checkpoint 6).
            press(KeyCode::Char('g'), KeyModifiers::CONTROL),
            Step::FrameWithout("Zoxide:"),
            // The jump by name, then accept (checkpoints 7 to 11).
            press(KeyCode::Char('x'), KeyModifiers::ALT),
        ]);
        steps.extend(typed("zoxide-jump"));
        steps.extend([
            Step::Frame("M-x"),
            press(KeyCode::Enter, KeyModifiers::NONE),
            Step::Frame("Zoxide:"),
        ]);
        steps.extend(typed("beta"));
        steps.extend([
            Step::Frame("Zoxide: beta"),
            press(KeyCode::Enter, KeyModifiers::NONE),
            Step::FrameWithout("Zoxide:"),
            Step::Frame("choice-beta"),
            // The jump from the directory listing, then cancel back to it
            // (checkpoints 12 and 13).
            press(KeyCode::Char('z'), KeyModifiers::ALT),
            Step::Frame("Zoxide:"),
            press(KeyCode::Char('g'), KeyModifiers::CONTROL),
            Step::FrameWithout("Zoxide:"),
            // Return to the document and open the listing by its real key.
            press(KeyCode::Char('g'), KeyModifiers::CONTROL),
            Step::FrameWithout("Search:"),
            press(KeyCode::Char('x'), KeyModifiers::NONE),
            press(KeyCode::Char('d'), KeyModifiers::NONE),
            Step::Frame("b.org"),
        ]);
        steps.extend(typed("b.org"));
        steps.extend([
            Step::Frame("1 match"),
            press(KeyCode::Char('x'), KeyModifiers::ALT),
            Step::Frame("M-x:"),
            press(KeyCode::Char('g'), KeyModifiers::CONTROL),
            Step::Frame("Search: b.org"),
            press(KeyCode::Char('z'), KeyModifiers::ALT),
            Step::Frame("Zoxide:"),
            press(KeyCode::Char('g'), KeyModifiers::CONTROL),
            Step::Frame("Search: b.org"),
            press(KeyCode::Char('-'), KeyModifiers::ALT),
        ]);
        let checkpoints = Rc::new(RefCell::new(Vec::new()));
        let script = Script::new(Rc::clone(&output), Rc::clone(&checkpoints), steps);
        let _script = key_input::ScriptSession::start(script).unwrap();
        let mut transport = tui::presenter::UiOutput::memory(Rc::clone(&output));
        let mut initialized = tui::bootstrap::Initialized {
            runtime,
            frame_scratch: Default::default(),
            winch: tui::resize_events::WinchFlag::register(),
            start_path: path.clone(),
            root_path: fixture.path(""),
            recent_files: vec![path],
            pending_initial_source: None,
            pending_entries: None,
            frontend_uri: None,
            extras: Default::default(),
        };
        let outcome = tui::run_core_loop(&source, None, &mut transport, &mut initialized).unwrap();
        std::assert_matches!(outcome, crate::pick::Outcome::Cancelled);
        let frames = output.borrow();
        let checkpoints = checkpoints.borrow();
        let shows = |index: usize, text: &str| {
            frames.frames[checkpoints[index]]
                .rows
                .iter()
                .any(|row| row.contains(text))
        };
        assert!(shows(5, "Zoxide:"), "fresh menu at width {width}");
        assert!(shows(6, "Alpha"), "document after cancel at width {width}");
        assert!(
            shows(11, "choice-beta"),
            "listing after accept at width {width}"
        );
        assert!(
            shows(12, "Zoxide:"),
            "jump from the listing at width {width}"
        );
        assert!(
            shows(13, "choice-beta"),
            "listing after cancel at width {width}"
        );
        let palette = &frames.frames[checkpoints[17]];
        let palette_row = palette
            .rows
            .iter()
            .find(|row| row.contains("M-x:"))
            .unwrap();
        assert!(
            palette_row.contains('/'),
            "palette counter: {palette_row:?}"
        );
        assert!(
            !palette.rows.iter().any(|row| row.contains("1 match")),
            "listing count in palette at width {width}"
        );
        let menu = &frames.frames[checkpoints[19]];
        let row = menu
            .rows
            .iter()
            .find(|row| row.contains("Zoxide:"))
            .unwrap();
        assert_eq!(
            row.split_once("Zoxide:").unwrap().1.trim(),
            "",
            "width {width}"
        );
        assert!(shows(20, "1 match"), "listing restored at width {width}");
        let records = trace_capture.records();
        for (command, admissions) in [
            (tui::ViewCommand::ZoxideJump, 5),
            (tui::ViewCommand::InputDeleteBackward, 2),
            (tui::ViewCommand::MenuCancel, 4),
        ] {
            let identity = command.identity();
            let ids: Vec<_> = records
                .iter()
                .filter_map(|record| match record {
                    Record::Command { context, name, .. } if *name == identity.short => {
                        Some(context.event_id)
                    }
                    _ => None,
                })
                .collect();
            assert_eq!(
                ids.len(),
                admissions,
                "{command:?} admissions at width {width}"
            );
            for id in ids {
                super::support::assert_trace_command(&records, id, command);
            }
        }
    }
}

/// A `*log*` entry that lands while `q` waits to leave `*log*` refreshes the
/// log without superseding the return: the previous buffer is shown.
#[test]
fn log_entry_during_pending_return_keeps_the_return() {
    if !super::support::isolated(
        module_path!(),
        "log_entry_during_pending_return_keeps_the_return",
    )
    .0
    {
        return;
    }
    let (_fixture, path, source) = document_script_fixture();
    let output = Rc::new(RefCell::new(TestOutput::new()));
    let checkpoints = Rc::new(RefCell::new(Vec::new()));
    let mut transport = tui::presenter::UiOutput::memory(Rc::clone(&output));
    let mut initialized = initialize_document_script(&source, &path, &mut transport);
    let release = tui::navigation::hold_next_worker(tui::navigation::HeldWorker::DocumentReturn);
    let script = Script::new(
        Rc::clone(&output),
        Rc::clone(&checkpoints),
        [
            Step::Frame("First"),
            Step::Input(Duration::ZERO, key(KeyCode::Char('g'), KeyModifiers::NONE)),
            Step::Input(Duration::ZERO, key(KeyCode::Char('l'), KeyModifiers::NONE)),
            Step::Frame("*log*"),
            Step::Input(Duration::ZERO, key(KeyCode::Char('q'), KeyModifiers::NONE)),
            Step::Notice("Probe entry"),
            Step::Frame("Probe entry"),
            Step::Release(release),
            Step::Frame("Second"),
            // Shown again, the log has the entry that landed meanwhile.
            Step::Input(Duration::ZERO, key(KeyCode::Char('g'), KeyModifiers::NONE)),
            Step::Input(Duration::ZERO, key(KeyCode::Char('l'), KeyModifiers::NONE)),
            // A frame over budget on a slow host adds PERF entries whose
            // context tables can fill the window; search from the log's start
            // to the entry so it is on screen.
            Step::Input(Duration::ZERO, key(KeyCode::Char('g'), KeyModifiers::NONE)),
            Step::Input(Duration::ZERO, key(KeyCode::Char('s'), KeyModifiers::NONE)),
            Step::Input(
                Duration::ZERO,
                key(KeyCode::Char('s'), KeyModifiers::CONTROL),
            ),
        ]
        .into_iter()
        .chain(typed("Probe"))
        .chain([Step::Frame("ERROR"), quit_key()]),
    );
    let _session = key_input::ScriptSession::start(script).unwrap();
    let (result, _) =
        tui::run_initialized_core(&source, None, &mut transport, &mut initialized, false);
    if result.is_err() {
        for f in &output.borrow().frames {
            eprintln!("FRAME\n{}", f.rows.join("\n"));
        }
    }
    std::assert_matches!(result.unwrap(), crate::pick::Outcome::Cancelled);
    let output = output.borrow();
    let checkpoints = checkpoints.borrow();
    for frame in [checkpoints[3], checkpoints[4]] {
        let rows = &output.frames[frame].rows;
        assert!(!rows.iter().any(|row| row.contains("superseded")));
    }
    let shown: Vec<_> = output.frames[checkpoints[4]]
        .rows
        .iter()
        .map(|row| pere_text::strip_ansi(row))
        .collect();
    assert!(
        shown
            .iter()
            .any(|row| row.contains("ERROR") && row.contains("Probe entry")),
        "log entry not shown:\n{}",
        shown.join("\n")
    );
}

/// A `*log*` entry that lands while a link followed from `*log*` resolves
/// leaves the log alone until the link lands, so the link is not dropped.
#[test]
fn log_entry_during_pending_log_link_keeps_the_link() {
    if !super::support::isolated(
        module_path!(),
        "log_entry_during_pending_log_link_keeps_the_link",
    )
    .0
    {
        return;
    }
    let (_fixture, path, source) = document_script_fixture();
    let output = Rc::new(RefCell::new(TestOutput::new()));
    let checkpoints = Rc::new(RefCell::new(Vec::new()));
    let mut transport = tui::presenter::UiOutput::memory(Rc::clone(&output));
    let mut initialized = initialize_document_script(&source, &path, &mut transport);
    let release = tui::navigation::hold_next_worker(tui::navigation::HeldWorker::LinkResolution);
    let script = Script::new(
        Rc::clone(&output),
        Rc::clone(&checkpoints),
        [
            Step::Frame("First"),
            Step::Input(Duration::ZERO, key(KeyCode::Char('g'), KeyModifiers::NONE)),
            Step::Input(Duration::ZERO, key(KeyCode::Char('l'), KeyModifiers::NONE)),
            Step::Frame("*log*"),
            // A frame over budget on a slow host adds a PERF entry, which
            // names the document and can push the earlier `Opened` entry off
            // screen. Show the log's start and click the entry's own link.
            Step::Input(Duration::ZERO, key(KeyCode::Char('g'), KeyModifiers::NONE)),
            Step::Input(Duration::ZERO, key(KeyCode::Char('s'), KeyModifiers::NONE)),
            Step::Shown("Opened"),
            // The `Opened` entry links to the document.
            Step::ClickIn(Duration::ZERO, "Opened", "sample.org"),
            Step::Notice("Probe entry"),
            Step::Frame("Probe entry"),
            Step::Release(release),
            Step::FrameWithout("*log*"),
            quit_key(),
        ],
    );
    let _session = key_input::ScriptSession::start(script).unwrap();
    let (result, _) =
        tui::run_initialized_core(&source, None, &mut transport, &mut initialized, false);
    if result.is_err() {
        for f in &output.borrow().frames {
            eprintln!("FRAME\n{}", f.rows.join("\n"));
        }
    }
    std::assert_matches!(result.unwrap(), crate::pick::Outcome::Cancelled);
    // The click started the held resolution, so the test is not vacuous.
    assert!(
        tui::navigation::take_worker_hold(tui::navigation::HeldWorker::LinkResolution).is_none()
    );
    let output = output.borrow();
    let landed = &output.frames[checkpoints.borrow()[4]].rows;
    assert!(landed.iter().any(|row| row.contains("First")));
}

// Count each command's admissions since the last call, and check that each
// admitted interaction traced that command.
fn assert_admissions(
    trace_capture: &TraceCapture,
    expected: &[(tui::ViewCommand, usize)],
    label: &str,
) {
    use crate::event_trace::Record;
    let records = trace_capture.records();
    for &(command, admissions) in expected {
        let identity = command.identity();
        let ids: Vec<_> = records
            .iter()
            .filter_map(|record| match record {
                Record::Command { context, name, .. } if *name == identity.short => {
                    Some(context.event_id)
                }
                _ => None,
            })
            .collect();
        assert_eq!(ids.len(), admissions, "{command:?} admissions {label}");
        for id in ids {
            super::support::assert_trace_command(&records, id, command);
        }
    }
}

pub(super) fn press(code: KeyCode, modifiers: KeyModifiers) -> Step {
    Step::Input(Duration::ZERO, key(code, modifiers))
}

pub(super) fn typed(text: &str) -> Vec<Step> {
    text.chars()
        .map(|ch| press(KeyCode::Char(ch), KeyModifiers::NONE))
        .collect()
}

fn named(name: &'static str) -> Vec<Step> {
    let mut steps = vec![press(KeyCode::Char('x'), KeyModifiers::ALT)];
    steps.extend(typed(name));
    steps.extend([Step::Frame(name), press(KeyCode::Enter, KeyModifiers::NONE)]);
    steps
}

// The `x d` directory window's own commands before the executor: entering a
// directory and its parent, selection mode with the selection command,
// the root toggle, a query with no match, bury back to the document, and
// accepting a file.
#[test]
fn directory_entry_commands_run_before_the_executor() {
    use crate::tui::frame_state::{Fixture, session};
    use std::fs;
    if !super::support::isolated(
        module_path!(),
        "directory_entry_commands_run_before_the_executor",
    )
    .0
    {
        return;
    }
    let fixture = Fixture::new("directory-entry-commands");
    fs::create_dir_all(fixture.path("sub")).unwrap();
    fs::write(fixture.path("sub/inner.org"), "* Inner\n").unwrap();
    let trace_capture = TraceCapture::start();
    for width in [100, 54] {
        let runtime = session(&fixture, width);
        let path = fixture.path("a.org");
        let raw = fs::read_to_string(&path).unwrap();
        let source = crate::document::OutlineDocument::from_source(
            &crate::document::mode::ORG_MODE,
            &raw,
            &path,
        );
        let output = Rc::new(RefCell::new(TestOutput::new()));
        output.borrow_mut().size = (width as u16, 30);
        let mut steps = vec![
            Step::Frame("Alpha"),
            press(KeyCode::Char('x'), KeyModifiers::NONE),
            press(KeyCode::Char('d'), KeyModifiers::NONE),
            Step::Frame("b.org"),
        ];
        // Enter on a directory descends into it (checkpoint 3).
        steps.extend(typed("sub"));
        steps.extend([
            Step::Frame("Search: sub"),
            press(KeyCode::Enter, KeyModifiers::NONE),
            Step::Frame("Search:  "),
            // The parent command returns to the fixture root (checkpoint 4).
            press(KeyCode::Char('l'), KeyModifiers::CONTROL),
            Step::Frame("b.org"),
        ]);
        // TAB selects the focused file without picker-mode; picker-mode
        // then switches the listing's selection keys off and on again,
        // keeping the selection.
        steps.extend(typed("b.org"));
        steps.extend([
            Step::Frame("1 match"),
            press(KeyCode::Tab, KeyModifiers::NONE),
            Step::Frame("1 selected"),
        ]);
        steps.extend(named("picker-mode"));
        steps.push(Step::Frame("picker-mode off"));
        steps.extend(named("picker-mode"));
        steps.extend([
            Step::Frame("picker-mode on"),
            // The root toggle has no project root above the fixture.
            press(KeyCode::Char('.'), KeyModifiers::ALT),
            Step::Frame("No project root above this directory"),
            press(KeyCode::Char('u'), KeyModifiers::CONTROL),
        ]);
        steps.extend(typed("zzz"));
        steps.extend([
            Step::Frame("0 matches"),
            press(KeyCode::Enter, KeyModifiers::NONE),
            Step::Frame("No match"),
            // Bury returns to the document.
            press(KeyCode::Char('g'), KeyModifiers::CONTROL),
            Step::FrameWithout("Search:"),
            press(KeyCode::Char('x'), KeyModifiers::NONE),
            press(KeyCode::Char('d'), KeyModifiers::NONE),
            Step::Frame("Search:"),
        ]);
        steps.extend(typed("b.org"));
        steps.extend([
            Step::Frame("1 match"),
            press(KeyCode::Enter, KeyModifiers::NONE),
            Step::FrameWithout("Search:"),
            press(KeyCode::Char('-'), KeyModifiers::ALT),
        ]);
        let checkpoints = Rc::new(RefCell::new(Vec::new()));
        let script = Script::new(Rc::clone(&output), Rc::clone(&checkpoints), steps);
        let _script = key_input::ScriptSession::start(script).unwrap();
        let mut transport = tui::presenter::UiOutput::memory(Rc::clone(&output));
        let mut initialized = tui::bootstrap::Initialized {
            runtime,
            frame_scratch: Default::default(),
            winch: tui::resize_events::WinchFlag::register(),
            start_path: path.clone(),
            root_path: path.clone(),
            recent_files: vec![path],
            pending_initial_source: None,
            pending_entries: None,
            frontend_uri: None,
            extras: Default::default(),
        };
        let outcome = tui::run_core_loop(&source, None, &mut transport, &mut initialized).unwrap();
        std::assert_matches!(outcome, crate::pick::Outcome::Cancelled);
        let frames = output.borrow();
        let checkpoints = checkpoints.borrow();
        let shows = |index: usize, text: &str| {
            frames.frames[checkpoints[index]]
                .rows
                .iter()
                .any(|row| row.contains(text))
        };
        assert!(shows(3, "inner.org"), "descended at width {width}");
        assert!(shows(4, "a.org"), "parent listing at width {width}");
        assert_eq!(
            initialized.runtime.navigation.telemetry_path(),
            fixture.path("b.org"),
            "accepted file at width {width}"
        );
        assert_eq!(
            initialized.runtime.navigation.selections.len(),
            1,
            "the selection outlives picker-mode and the listing at width {width}"
        );
        assert_admissions(
            &trace_capture,
            &[
                (tui::ViewCommand::EntryParent, 1),
                (tui::ViewCommand::PickerMode, 2),
                (tui::ViewCommand::SelectionDwim, 1),
                (tui::ViewCommand::EntryToggleRoot, 1),
                (tui::ViewCommand::BuryBuffer, 1),
            ],
            &format!("at width {width}"),
        );
    }
}

// A pick invocation's commands before the executor: selection and review,
// explicit acceptance, and the three ways the launcher quits (bury, kill and
// the picker's cancel). The pick gate refuses picker-mode before admission.
super::support::case_tests! { pick_commands_case;
    pick_commands_accept_wide(100, "accept");
    pick_commands_accept_phone(54, "accept");
    pick_commands_bury_quits(54, "bury");
    pick_commands_kill_quits(100, "kill");
    pick_commands_cancel_quits(54, "cancel");
}
fn pick_commands_case(width: usize, ending: &str, name: &str) {
    if !super::support::isolated(module_path!(), name).0 {
        return;
    }
    let fixture = crate::test_fixtures::FixtureDir::new(&[
        ("sample.org", b"* First\n"),
        ("other.org", b"* Other\n"),
    ]);
    let root = fixture.path().to_owned();
    let source = crate::document::OutlineDocument::from_projection(
        crate::test_fixtures::CATALOG.fallback(),
        Projection::plain(std::borrow::Cow::Borrowed("")),
    )
    .unwrap();
    {
        let launch = tui::entry_view::EntryLaunch {
            mode: &crate::mode::DIRECTORY_MODE,
            invocation_directory: root.clone(),
            root: tui::entry_view::EntryRootStart::Explicit(root.clone()),
            pick_startup: None,
            query: String::new(),
        };
        let options = crate::pick::Options {
            single: false,
            format: crate::pick::Format::Text,
            types: crate::pick::Types::DEFAULT,
            invocation_cwd: root.clone(),
            initial_query: "sample.org".into(),
            resume: None,
        };
        let output = Rc::new(RefCell::new(TestOutput::new()));
        output.borrow_mut().size = (width as u16, 30);
        let mut steps = vec![Step::Frame("sample.org")];
        steps.extend([
            press(KeyCode::Tab, KeyModifiers::NONE),
            Step::Frame("1 selected"),
        ]);
        steps.extend(named("picker-review-selection"));
        steps.push(Step::Frame("1 selected"));
        steps.extend(named("picker-review-selection"));
        steps.push(Step::Frame("Search: sample.org"));
        match ending {
            "accept" => steps.extend(named("picker-accept")),
            "bury" => steps.push(press(KeyCode::Char('g'), KeyModifiers::CONTROL)),
            "kill" => steps.extend(named("kill-buffer")),
            _ => steps.extend(named("picker-cancel")),
        }
        steps.push(Step::AwaitExit);
        let script = Script::new(Rc::clone(&output), Rc::new(RefCell::new(Vec::new())), steps);
        let _session = key_input::ScriptSession::start(script).unwrap();
        let mut transport = tui::presenter::UiOutput::memory(Rc::clone(&output));
        let (result, _) = tui::run_core_with_setup(
            &source,
            &root.join(crate::mode::LAUNCHER_NAME),
            &mut transport,
            tui::bootstrap::scripted_pick_startup(launch, options),
            false,
            |_| {},
        );
        let label = format!("{ending} at width {width}");
        match (ending, result.unwrap()) {
            ("accept", crate::pick::Outcome::Accepted(result)) => assert_eq!(
                result.results,
                vec![crate::pick::PickResult::File {
                    path: root.join("sample.org"),
                }],
                "{label}"
            ),
            ("bury" | "kill" | "cancel", crate::pick::Outcome::Cancelled) => {}
            (_, result) => panic!("unexpected picker outcome {label}: {result:?}"),
        }
    }
}

/// Runtime command registration uses the existing real-loop fixture. Major
/// mode registration follows the ordinary loading and command paths.
#[test]
fn registered_command_runs_by_key_and_by_m_x() {
    if !super::support::isolated(module_path!(), "registered_command_runs_by_key_and_by_m_x").0 {
        return;
    }
    use crate::tui::frame_state::{Fixture, session};
    use crate::tui::keymap::registry::{native_runs, registered_mode_keymap};
    let fixture = Fixture::new("registered-command-loop");
    let path = fixture.path("a.org");
    std::fs::write(&path, "* Alpha\nBody text.\n").unwrap();
    let mut runtime = session(&fixture, 100);
    let (keymap, _, mode) = registered_mode_keymap();
    runtime.registry = keymap.registry().clone();
    runtime.navigation.registry = runtime.registry.clone();
    runtime
        .navigation
        .app
        .configure_registry(runtime.registry.clone());
    runtime.frame.input.keymap = keymap;
    let mut steps = vec![Step::Frame("Alpha")];
    steps.extend(named_command_steps("derived/org-mode"));
    steps.extend([
        Step::Frame("Derived Org"),
        Step::Input(
            Duration::ZERO,
            key(KeyCode::Char('c'), KeyModifiers::CONTROL),
        ),
        Step::Input(Duration::ZERO, key(KeyCode::Char('h'), KeyModifiers::NONE)),
        Step::DoorbellFrame("Registered run 1"),
    ]);
    steps.extend(named_command_steps("ext/hello"));
    steps.extend([Step::Frame("Registered run 2"), quit_key()]);
    let (initialized, _) = run_session_steps(runtime, &path, steps);
    assert_eq!(native_runs(&initialized.runtime), 2);
    assert_eq!(initialized.runtime.navigation.major_mode(), mode);
}

/// decision-startup: with an extension configured, nothing of the extension
/// host runs before the first frame is flushed. The engine, the manifest and
/// component read, and every instantiation wait for a trigger (the first
/// outline request or extension command), so a plain startup to the first
/// frame leaves all three counters at zero.
#[cfg(feature = "ext")]
#[test]
fn configured_extension_does_no_host_work_before_the_first_frame() {
    use crate::test_fixtures::FixtureDir;
    let wasm = pere_ext::fixture::calls();
    let manifest = crate::ext::manifest::fixture_manifest(&wasm, "");
    let files = FixtureDir::new(&[
        ("plugin/manifest.toml", manifest.as_bytes()),
        ("plugin/guest.wasm", &wasm),
    ]);
    let fixture = tui::frame_state::Fixture::new("extension-startup-guard");
    let path = fixture.path("a.org");
    let mut runtime = tui::frame_state::session(&fixture, 100);
    runtime.extensions = Some(crate::tui::commands::guest::GuestCommands::new(
        vec![files.path().join("plugin")],
        Ok(files.path().join("cache")),
    ));
    let activity = runtime.extensions.as_ref().unwrap().host.activity();
    // Only the first frame and the quit key run; neither reaches the host.
    let (_initialized, _) =
        run_session_steps(runtime, &path, vec![Step::Frame("Alpha"), quit_key()]);
    assert_eq!(
        activity.counts(),
        crate::ext::host::Counts::default(),
        "host work happened by the first frame"
    );
    assert!(!files.path().join("cache").exists());
}

/// This test is the terminal executable for the command acceptance script.
/// Registration remains test-only; input and frames use production owners.
#[cfg(feature = "ext")]
#[test]
#[ignore = "requires a controlling terminal and the source-built command component"]
fn guest_command_terminal_driver() {
    use std::path::PathBuf;
    let path = PathBuf::from(
        std::env::var_os("PERE_COMMAND_DOCUMENT")
            .expect("set PERE_COMMAND_DOCUMENT to the terminal fixture"),
    );
    let text = std::fs::read_to_string(&path).unwrap();
    let source = crate::document::OutlineDocument::from_source(
        &crate::document::mode::ORG_MODE,
        &text,
        &path,
    );
    let mut output = tui::presenter::UiOutput::stdout();
    let guard = tui::presenter::TerminalGuard::new(&output).unwrap();
    let input = tui::key_input::Session::start(true, None, Duration::from_millis(10)).unwrap();
    // Worker result channels capture this owner during bootstrap. A disabled
    // listener leaves test builds with only their withheld signal fallback.
    crate::wake::NotificationContext::capture().publish(crate::wake::WORKER_RESULTS);
    assert_ne!(
        key_input::pending_worker_bits() & crate::wake::WORKER_RESULTS,
        0
    );
    let mut initialized = tui::bootstrap::initialize(
        &source,
        &path,
        None,
        false,
        tui::bootstrap::Startup::for_test(),
        &mut output,
    )
    .unwrap();
    crate::tui::commands::guest::tests::install(&mut initialized.runtime);
    let (result, report) =
        tui::run_initialized_core(&source, None, &mut output, &mut initialized, true);
    drop(input);
    guard.finish().unwrap();
    assert!(report.message().is_none());
    result.unwrap();
    println!(
        "EXTENSION_PROOF {}",
        serde_json::to_string(&initialized.runtime.extensions.as_ref().unwrap().samples).unwrap()
    );
}

#[cfg(feature = "ext")]
#[test]
#[ignore = "requires the source-built command component"]
fn guest_key_deadline_reaches_one_log_entry_and_its_original_statistics_root() {
    use crate::event_trace::{AttributeValue, Record};
    if !crate::test_fixtures::run_isolated(
        "tui::tests::loop_harness::guest_key_deadline_reaches_one_log_entry_and_its_original_statistics_root",
        |command| {
            command.arg("--ignored");
        },
    ) {
        return;
    }
    let fixture = tui::frame_state::Fixture::new("guest-key-loop");
    let path = fixture.path("a.org");
    let mut runtime = tui::frame_state::session(&fixture, 100);
    let commands = crate::tui::commands::guest::tests::install(&mut runtime);
    let trace = TraceCapture::start();
    let (initialized, _) = run_session_steps(
        runtime,
        &path,
        [
            Step::Frame("Alpha"),
            Step::Input(Duration::ZERO, key(KeyCode::F(5), KeyModifiers::NONE)),
            Step::DoorbellFrame("Command next-word-line: effects applied"),
            Step::Input(Duration::ZERO, key(KeyCode::F(8), KeyModifiers::NONE)),
            Step::DoorbellFrame("Command native-next-word-line: effects applied"),
            Step::Input(Duration::ZERO, key(KeyCode::F(7), KeyModifiers::NONE)),
            Step::Frame("deadline"),
            Step::Input(Duration::ZERO, key(KeyCode::Down, KeyModifiers::NONE)),
            Step::Frame("Alpha"),
            quit_key(),
        ]
        .into(),
    );
    let log = initialized.runtime.messages.org_source().text.into_owned();
    assert_eq!(log.matches("ext/spin:").count(), 1, "{log}");
    assert_eq!(
        initialized.runtime.extensions.as_ref().unwrap().adoptions,
        2
    );
    let records = trace.records();
    let moved = records
        .iter()
        .find_map(|record| match record {
            Record::InputKey { id, key } if key.code == KeyCode::F(5) => Some(*id),
            _ => None,
        })
        .unwrap();
    let ended = records
        .iter()
        .find_map(|record| match record {
            Record::EventEnded {
                id,
                outcome: crate::event_trace::Outcome::Presented,
                ended,
                ..
            } if *id == moved => Some(*ended),
            _ => None,
        })
        .expect("the guest key completes as Presented on its effect frame");
    assert!(records.iter().any(|record| matches!(record,
        Record::Presentation { id, at, .. } if *id == moved && *at == ended)));
    let id = records
        .iter()
        .find_map(|record| match record {
            Record::InputKey { id, key } if key.code == KeyCode::F(7) => Some(*id),
            _ => None,
        })
        .unwrap();
    super::support::assert_trace_command(&records, id, commands[2]);
    for (key, expected) in [
        (crate::worker::TASK_NAMESPACE, "ext"),
        (crate::worker::TASK_CALL, "spin"),
    ] {
        assert!(records.iter().any(|record| matches!(record,
            Record::Attribute { context, key: actual, value: AttributeValue::Text(value) }
                if context.event_id == id && *actual == key && *value == expected)));
    }
}

super::support::case_tests! { zoxide_unindexed_case;
    /// C1297: a path query lists a directory zoxide has not indexed.
    zoxide_path_query_reaches_an_unindexed_directory("path", 100);
    zoxide_path_query_reaches_an_unindexed_directory_on_a_phone("path", 54);
    /// C1297: Enter on a listing's child continues inside a zoxide result.
    zoxide_result_listing_descends_to_an_unindexed_child("descend", 100);
    zoxide_result_listing_descends_to_an_unindexed_child_on_a_phone("descend", 54);
    /// C1297: `C-l` moves from a zoxide result to its unindexed parent.
    zoxide_result_listing_moves_to_its_unindexed_parent("parent", 100);
    zoxide_result_listing_moves_to_its_unindexed_parent_on_a_phone("parent", 54);
    /// C1297: a root path segment click browses an unindexed ancestor.
    zoxide_result_segment_click_browses_an_unindexed_ancestor("segment", 100);
    zoxide_result_segment_click_browses_an_unindexed_ancestor_on_a_phone("segment", 54);
    /// C1320: one Enter on a leaf prints that directory.
    zoxide_enter_accepts_a_leaf_at_once("once", 100);
    /// C1320: one Enter on a shared stem with an empty query prints the stem.
    zoxide_enter_accepts_a_shared_stem_at_once("stem", 100);
    /// C1320: one Enter on a path query's directory row prints that directory.
    zoxide_enter_accepts_a_path_query_row_at_once("pathrow", 100);
}
/// Standalone `pere zoxide`: each route to a directory outside zoxide's
/// history, ending in the listing's double-Enter acceptance of the focused
/// root. Each width runs in its own process: tracing installs once.
fn zoxide_unindexed_case(route: &str, width: u16, name: &str) {
    if !super::support::isolated(module_path!(), name).0 {
        return;
    }
    let fixture = crate::test_fixtures::FixtureDir::new(&[
        ("indexed/kid/leaf-mark/file.org", b"* Leaf\n"),
        ("other/deep/file.org", b"* Deep\n"),
        ("zoxide/db.txt", b""),
    ]);
    let root = fixture.path().to_owned();
    let mut database = format!("0\t1\t{}\n", root.join("indexed").display());
    if route == "stem" {
        database.push_str(&format!("0\t1\t{}\n", root.join("indexed/kid").display()));
    }
    std::fs::write(root.join("zoxide/db.txt"), database).unwrap();
    tui::zoxide::capture_startup_settings(Arc::new(tui::zoxide::Settings::from_environment(
        |name| (name == "_ZO_DATA_DIR").then(|| root.join("zoxide").into_os_string()),
        Some(root.clone()),
    )));
    let segment: &'static str = Box::leak(
        root.file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned()
            .into_boxed_str(),
    );
    let press = |code, modifiers| Step::Input(Duration::ZERO, key(code, modifiers));
    let enter = || press(KeyCode::Enter, KeyModifiers::NONE);
    // M-RET continues into the focused entry's listing.
    let continue_into = || press(KeyCode::Enter, KeyModifiers::ALT);
    let (query, expected) = match route {
        "path" => ("./other/", root.join("other/deep")),
        "pathrow" => ("./other/", root.join("other")),
        "once" => ("indexed", root.join("indexed")),
        "stem" => ("", root.join("indexed")),
        "descend" => ("indexed", root.join("indexed/kid")),
        _ => ("indexed", root.clone()),
    };
    {
        let source = crate::document::OutlineDocument::from_projection(
            crate::test_fixtures::CATALOG.fallback(),
            Projection::plain(std::borrow::Cow::Borrowed("")),
        )
        .unwrap();
        let launch = tui::entry_view::EntryLaunch {
            mode: &crate::mode::DIRECTORY_MODE,
            invocation_directory: root.clone(),
            root: tui::entry_view::EntryRootStart::Explicit(root.clone()),
            pick_startup: None,
            query: String::new(),
        };
        let options = crate::pick::Options {
            single: true,
            format: crate::pick::Format::Text,
            types: crate::pick::Types::DIRECTORY,
            invocation_cwd: root.clone(),
            initial_query: query.to_owned(),
            resume: None,
        };
        let mut steps = vec![Step::Frame("Zoxide:")];
        match route {
            "path" => steps.extend([
                Step::Frame("deep/"),
                press(KeyCode::Down, KeyModifiers::NONE),
                continue_into(),
                Step::FrameWithout("Zoxide:"),
            ]),
            "once" | "stem" => {}
            "pathrow" => steps.push(Step::Frame("deep/")),
            "descend" => steps.extend([
                continue_into(),
                Step::FrameWithout("Zoxide:"),
                Step::Frame("leaf-mark/"),
                press(KeyCode::Down, KeyModifiers::NONE),
                enter(),
                // The root row spells the entered child after its parent.
                Step::Frame("indexed/kid/"),
            ]),
            "parent" => steps.extend([
                continue_into(),
                Step::FrameWithout("Zoxide:"),
                press(KeyCode::Char('l'), KeyModifiers::CONTROL),
                Step::Frame("other/"),
            ]),
            _ => steps.extend([
                continue_into(),
                Step::FrameWithout("Zoxide:"),
                Step::Frame("kid/"),
                Step::ClickIn(Duration::ZERO, "indexed/", segment),
                Step::Frame("other/"),
            ]),
        }
        if matches!(route, "parent" | "segment") {
            // Clearing a query restores the root after parent navigation
            // selected the directory just left.
            steps.extend([
                press(KeyCode::Char('x'), KeyModifiers::NONE),
                press(KeyCode::Char('u'), KeyModifiers::CONTROL),
                Step::Frame("other/"),
            ]);
        }
        steps.extend([enter(), Step::AwaitExit]);
        let output = Rc::new(RefCell::new(TestOutput::new()));
        output.borrow_mut().size = (width, 30);
        let checkpoints = Rc::new(RefCell::new(Vec::new()));
        let script = Script::new(Rc::clone(&output), Rc::clone(&checkpoints), steps);
        let _session = key_input::ScriptSession::start(script).unwrap();
        let mut transport = tui::presenter::UiOutput::memory(Rc::clone(&output));
        let (result, report) = tui::run_core_with_setup(
            &source,
            &root.join(crate::mode::LAUNCHER_NAME),
            &mut transport,
            tui::bootstrap::scripted_zoxide_pick_startup(
                launch,
                options,
                tui::ZoxideChoice::Accept,
            ),
            false,
            |runtime| install_shutdown_probe(runtime, fixture.path()),
        );
        assert_shutdown(report, false);
        match result.unwrap() {
            crate::pick::Outcome::Accepted(result) => assert_eq!(
                result.results,
                vec![crate::pick::PickResult::Directory {
                    path: expected.clone()
                }],
                "{route} at width {width}"
            ),
            outcome => panic!("{route} at width {width}: {outcome:?}"),
        }
    }
}

/// The real README heading selects its source marker through the S key.
#[test]
fn readme_heading_selection_uses_the_marker() {
    if !isolated(module_path!(), "readme_heading_selection_uses_the_marker").0 {
        return;
    }
    let fixture = Fixture::new("readme-heading-selection");
    // README.md at 754c5e3571fff58294c8c43366ca92e22d639dc7 starts here.
    let readme = include_str!("../../../README.md");
    assert!(readme.starts_with("# peregrine\n"));
    let mut heading_columns = Vec::new();
    for (name, raw, mode, heading, expected, exact) in [
        (
            "README.md",
            readme,
            &MARKDOWN_MODE,
            "peregrine",
            Some("README.md:1:1"),
            true,
        ),
        (
            "heading.md",
            "## Markdown heading\n",
            &MARKDOWN_MODE,
            "Markdown heading",
            None,
            true,
        ),
        (
            "classic-readme.md",
            "## Installation ##\n\nRun the installer to get started.\n",
            &MARKDOWN_MODE,
            "Installation",
            Some("classic-readme.md:1:1"),
            true,
        ),
        (
            "setext-readme.md",
            "Installation\n============\n\nRun the installer to get started.\n",
            &MARKDOWN_MODE,
            "Installation",
            Some("setext-readme.md:1:1"),
            true,
        ),
        (
            "section-readme.md",
            "Installation\n------------\n\nRun the installer to get started.\n",
            &MARKDOWN_MODE,
            "Installation",
            Some("section-readme.md:1:1"),
            true,
        ),
        (
            "classic-title.md",
            "## Installation ##\n\nRun the installer to get started.\n",
            &MARKDOWN_MODE,
            "Installation",
            Some("classic-title.md:1:6"),
            true,
        ),
        (
            "setext-title.md",
            "Installation\n============\n\nRun the installer to get started.\n",
            &MARKDOWN_MODE,
            "Installation",
            Some("setext-title.md:1:4"),
            true,
        ),
        (
            "short-readme.md",
            "a\n---\n\nNotes for contributors.\n",
            &MARKDOWN_MODE,
            "a",
            None,
            false,
        ),
        (
            "unicode-readme.md",
            "Équipe\n======\n\nNotes for contributors.\n",
            &MARKDOWN_MODE,
            "Équipe",
            None,
            false,
        ),
        (
            "heading.org",
            "** Org heading\n",
            &ORG_MODE,
            "Org heading",
            None,
            true,
        ),
    ] {
        let path = fixture.path(name);
        write(&path, raw).unwrap();
        let source = OutlineDocument::from_source(mode, raw, &path);
        let mut runtime = session(&fixture, 100);
        let app = App::from_document(&source, &path, 100, 30);
        runtime.navigation.switch_buffer(
            (path.clone(), None),
            Buffer::Document(Box::new(DocumentBuffer::new(app, source.clone()))),
            Leave::BACK,
        );
        let output = Rc::new(RefCell::new(TestOutput::new()));
        let mut steps = vec![Step::Frame(heading)];
        if name.ends_with("-title.md") {
            steps.extend((0..4).map(|_| press(KeyCode::Right, KeyModifiers::NONE)));
        }
        steps.extend([
            press(KeyCode::Char('S'), KeyModifiers::SHIFT),
            Step::Frame(if exact {
                "1 selected"
            } else {
                "Point has no exact position"
            }),
            press(KeyCode::Char('-'), KeyModifiers::ALT),
        ]);
        let script = Script::new(Rc::clone(&output), Rc::new(RefCell::new(Vec::new())), steps);
        let _script = key_input::ScriptSession::start(script).unwrap();
        let mut transport = UiOutput::memory(output);
        let mut initialized = Initialized {
            runtime,
            frame_scratch: Default::default(),
            winch: WinchFlag::register(),
            start_path: path.clone(),
            root_path: fixture.path(""),
            recent_files: vec![path],
            pending_initial_source: None,
            pending_entries: None,
            frontend_uri: None,
            extras: Default::default(),
        };
        run_core_loop(&source, None, &mut transport, &mut initialized).unwrap();
        let selected = initialized.runtime.navigation.selections.members();
        if !exact {
            assert!(selected.is_empty());
            continue;
        }
        assert_eq!(selected.len(), 1);
        let label = &selected[0].label;
        if let Some(expected) = expected {
            assert!(label.ends_with(expected), "{label}");
        } else {
            let (line, column) = label.rsplit_once(':').unwrap();
            assert!(line.ends_with(":1"), "{label}");
            heading_columns.push(column.parse::<usize>().unwrap());
        }
    }
    assert_eq!(heading_columns.len(), 2);
    assert_eq!(heading_columns[0], heading_columns[1]);
}
