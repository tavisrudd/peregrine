//! Drive the real loop through typed input and completed-frame barriers.

use super::support::TestOutput;
use crate::tui::{
    self,
    key_input::{self, PollResult, Source},
};
use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use std::{
    cell::RefCell,
    collections::VecDeque,
    io,
    rc::Rc,
    time::{Duration, Instant},
};

#[derive(Debug)]
enum Step {
    Frame(&'static str),
    Input(Duration, Event),
    Click(Duration, &'static str),
    Timeout,
    Worker,
}

struct Script {
    steps: VecDeque<Step>,
    output: Rc<RefCell<TestOutput>>,
    epoch: Instant,
    deadline: Instant,
    last_frame: usize,
    checkpoints: Rc<RefCell<Vec<usize>>>,
    worker: Option<crate::worker::WorkerJob<()>>,
}

impl Script {
    fn new(
        output: Rc<RefCell<TestOutput>>,
        checkpoints: Rc<RefCell<Vec<usize>>>,
        steps: impl IntoIterator<Item = Step>,
    ) -> Self {
        let steps: VecDeque<_> = steps.into_iter().collect();
        let mut last = Duration::ZERO;
        for step in &steps {
            if let Step::Input(offset, _) | Step::Click(offset, _) = step {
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
        }
    }
    fn wait(&self, timeout: Duration) -> io::Result<PollResult> {
        if key_input::wait_scripted_wake(timeout.min(Duration::from_millis(20)))? {
            Ok(PollResult::Worker)
        } else {
            Ok(PollResult::Timeout)
        }
    }
}
impl Source for Script {
    fn poll(&mut self, timeout: Duration) -> io::Result<PollResult> {
        loop {
            if Instant::now() >= self.deadline {
                return Err(io::Error::other(format!(
                    "script watchdog expired at {:?}",
                    self.steps.front()
                )));
            }
            match self.steps.front() {
                Some(Step::Input(..) | Step::Click(..)) => return Ok(PollResult::Ready),
                Some(Step::Timeout) => {
                    self.steps.pop_front();
                    return Ok(PollResult::Timeout);
                }
                Some(Step::Frame(text)) => {
                    let output = self.output.borrow();
                    if output.frames.len() > self.last_frame
                        && output
                            .frames
                            .last()
                            .is_some_and(|frame| frame.rows.iter().any(|row| row.contains(text)))
                    {
                        self.last_frame = output.frames.len();
                        self.checkpoints.borrow_mut().push(self.last_frame - 1);
                        drop(output);
                        self.steps.pop_front();
                    } else {
                        drop(output);
                        return self.wait(timeout);
                    }
                }
                Some(Step::Worker) => {
                    if self.worker.is_none() {
                        self.worker = Some(crate::worker::WorkerJob::spawn_waking(
                            "script wake",
                            |_| Ok(()),
                        ));
                    }
                    let ready = self.wait(timeout)?;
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
                None => return Err(io::Error::other("script exhausted before quit")),
            }
        }
    }
    fn read(&mut self) -> io::Result<Event> {
        self.read_stamped().map(|(event, _, _)| event)
    }
    fn read_stamped(&mut self) -> io::Result<(Event, Instant, Instant)> {
        let (offset, event) = match self.steps.pop_front() {
            Some(Step::Input(offset, event)) => (offset, event),
            Some(Step::Click(offset, text)) => {
                let output = self.output.borrow();
                let frame = output
                    .frames
                    .last()
                    .ok_or_else(|| io::Error::other("click needs a completed frame"))?;
                let (row, byte) = frame
                    .rows
                    .iter()
                    .enumerate()
                    .find_map(|(row, line)| line.find(text).map(|byte| (row, byte)))
                    .ok_or_else(|| io::Error::other(format!("click target {text:?} is absent")))?;
                let column = tui::visible_width(&frame.rows[row][..byte]);
                (
                    offset,
                    Event::Mouse(MouseEvent {
                        kind: MouseEventKind::Down(MouseButton::Left),
                        column: column as u16,
                        row: row as u16,
                        modifiers: KeyModifiers::NONE,
                    }),
                )
            }
            _ => return Err(io::Error::other("script read without input")),
        };
        if let Event::Resize(width, height) = event {
            self.output.borrow_mut().size = (width, height);
        }
        let at = self.epoch + offset;
        Ok((event, at, at))
    }
}

fn key(code: KeyCode, modifiers: KeyModifiers) -> Event {
    Event::Key(KeyEvent::new(code, modifiers))
}

fn assert_cursor(frame: &super::support::TestFrame, cursor: (usize, usize), row: &str, cell: char) {
    assert_eq!(frame.cursor, Some(cursor));
    let text = pere_text::strip_ansi(&frame.rows[cursor.1]);
    assert_eq!(text.trim_end(), row);
    assert_eq!(text.chars().nth(cursor.0), Some(cell));
}

#[test]
fn document_loop_replays_events_and_worker_wake() {
    let state =
        crate::test_fixtures::FixtureDir::new(&[("config/empty", b""), ("state/empty", b"")]);
    if !crate::test_fixtures::run_isolated(
        "tui::tests::loop_harness::document_loop_replays_events_and_worker_wake",
        |command| {
            command.env("XDG_CONFIG_HOME", state.path().join("config"));
            command.env("XDG_STATE_HOME", state.path().join("state"));
        },
    ) {
        return;
    }
    let fixture = crate::test_fixtures::FixtureDir::new(&[(
        "sample.org",
        b"* First\nBody\n* Second\nMore\n",
    )]);
    let path = fixture.path().join("sample.org");
    let source = crate::document::OutlineDocument::from_source(
        &crate::mode::ORG_MODE,
        "* First\nBody\n* Second\nMore\n",
        &path,
    );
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
            Step::Click(Duration::from_millis(2), "Second"),
            Step::Frame("Second"),
            Step::Input(
                Duration::from_millis(3),
                key(KeyCode::Char('x'), KeyModifiers::NONE),
            ),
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
    let (result, _) = tui::run_core(
        &source,
        &path,
        None,
        false,
        tui::bootstrap::Startup::default(),
        &mut transport,
        false,
    );
    assert!(matches!(result.unwrap(), crate::pick::Outcome::Cancelled));
    assert_eq!(transport.size().unwrap(), (54, 30));
    let output = output.borrow();
    assert!(output.frames.len() >= 5);
    let checkpoints = checkpoints.borrow();
    assert_cursor(&output.frames[checkpoints[0]], (0, 0), "● First", '●');
    assert_cursor(&output.frames[checkpoints[1]], (2, 1), "  Body", 'B');
    assert_cursor(&output.frames[checkpoints[2]], (2, 2), "● Second", 'S');
    assert!(output.frames.iter().any(|frame| frame.size == (54, 30)));
    assert!(output
        .frames
        .iter()
        .any(|frame| frame.rows.iter().any(|row| row.contains("Buffers"))));
    assert_eq!(output.size, (54, 30));
    assert!(output.frames.iter().any(|frame| frame
        .rows
        .iter()
        .any(|row| pere_text::strip_ansi(row).contains("First"))));
}

#[test]
fn source_loop_opens_fixture_and_quits() {
    let state =
        crate::test_fixtures::FixtureDir::new(&[("config/empty", b""), ("state/empty", b"")]);
    if !crate::test_fixtures::run_isolated(
        "tui::tests::loop_harness::source_loop_opens_fixture_and_quits",
        |command| {
            command.env("XDG_CONFIG_HOME", state.path().join("config"));
            command.env("XDG_STATE_HOME", state.path().join("state"));
        },
    ) {
        return;
    }
    let fixture = crate::test_fixtures::FixtureDir::new(&[(
        "sample.rs",
        b"fn sample_function() {
    let number = 42;
}
",
    )]);
    let path = fixture.path().join("sample.rs");
    let source = crate::document::OutlineDocument::from_projection(
        crate::mode::placeholder_mode(),
        crate::document::Projection::plain(std::borrow::Cow::Borrowed("")),
    )
    .unwrap();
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
    let link = tui::FileLink {
        path: path.clone(),
        revision: None,
        line: None,
        search: None,
        column: None,
    };
    let job = tui::async_open::prepare_initial_source(link, None, None, 100, 30);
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
    assert!(matches!(result.unwrap(), crate::pick::Outcome::Cancelled));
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
    assert!(output
        .frames
        .iter()
        .any(|frame| frame.rows.iter().any(|row| row.contains("sample_function"))));
}
